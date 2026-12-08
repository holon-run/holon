import ast
import base64
import copy
import hashlib
import io
import json
import subprocess
import tempfile
import unittest
from contextlib import ExitStack, contextmanager, nullcontext, redirect_stderr, redirect_stdout
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from importlib.util import resolve_name
from pathlib import Path
from threading import Barrier, Lock
from urllib.parse import parse_qs, urlsplit
from unittest.mock import Mock, patch

from scripts.release_mirror.github import GitHub, open_target, sync_release
from scripts.release_mirror.github import main as mirror_main
from scripts.release_mirror.local import LocalOrigin
from scripts.release_mirror import oidc, oss
from scripts.release_mirror.sync import (
    LATEST, MirrorError, UnknownCommit, fixed_key, publish, response_cache_control,
)


TAG = "v1.10.0"
PUBLISHED = "2026-11-30T23:19:30Z"
REPO = "holon-run/holon"
MAIN = "refs/heads/main"
COMMIT = "a" * 40
PUBLISH_JOB = "Publish GitHub release"


class FixtureResponse(io.BytesIO):
    def __init__(self, status, data=b"", **headers):
        super().__init__(data)
        self.status, self.headers = status, headers

    def getheader(self, name, default=None):
        return self.headers.get(name.lower(), default)


class OssFixture:
    """Offline model of the documented append-position and create-only API."""

    def __init__(self):
        self.length = 2
        self.objects = {}
        self.mutex = Lock()
        self.race = None
        self.drop_pointer = None
        self.drop_acquire = False
        self.fixed_conflict = False
        self.corrupt_read = False
        self.writes = []
        self.append_positions = []

    def connection(self, host, timeout):
        if host != "fixture-bucket.oss-cn-hangzhou.aliyuncs.com":
            raise AssertionError("unexpected outbound host")
        connection = Mock()
        connection.request.side_effect = lambda *a, **kw: setattr(
            connection.getresponse, "side_effect", lambda: self.response(*a, **kw),
        )
        return connection

    def response(self, method, path, body, headers):
        url = urlsplit(path)
        key = url.path.removeprefix("/")
        if method == "HEAD":
            self.assert_lock_key(key)
            length = self.length
            if self.race:
                self.race.wait(timeout=5)
            if length is None:
                return FixtureResponse(404)
            return FixtureResponse(200, **{
                "x-oss-object-type": "Appendable",
                "x-oss-storage-class": "Standard",
                "x-oss-next-append-position": str(length),
                "content-length": str(length),
            })
        if method == "POST":
            self.assert_lock_key(key)
            pos = int(parse_qs(url.query)["position"][0])
            with self.mutex:
                self.append_positions.append(pos)
                if self.length != pos:
                    return FixtureResponse(409, **{"x-oss-next-append-position": str(self.length)})
                self.length += len(body)
                if self.drop_acquire and not pos % 2:
                    raise TimeoutError
                return FixtureResponse(200, **{"x-oss-next-append-position": str(self.length)})
        if method == "GET":
            if key not in self.objects:
                return FixtureResponse(404)
            data = self.objects[key]
            if self.corrupt_read and key != LATEST:
                data = bytes([data[0] ^ 1]) + data[1:]
            return FixtureResponse(200, data, **{"content-length": str(len(data))})
        if method != "PUT" or self.length % 2 != 1:
            raise AssertionError("unexpected request or PUT outside lock")
        data = body if isinstance(body, bytes) else body.read()
        if len(data) != int(headers["content-length"]):
            raise AssertionError("bad upload length")
        if key == LATEST:
            if self.drop_pointer == "rejected":
                return FixtureResponse(403)
            if self.drop_pointer == "pending":
                raise TimeoutError
        else:
            if headers["x-oss-forbid-overwrite"] != "true":
                raise AssertionError("fixed PUT must be create-only")
            if self.fixed_conflict:
                self.objects[key] = data
                self.fixed_conflict = False
                return FixtureResponse(409)
            if key in self.objects:
                raise AssertionError("rewrote fixed key")
        self.objects[key] = data
        self.writes.append(key)
        if key == LATEST and self.drop_pointer == "committed":
            raise TimeoutError
        return FixtureResponse(200)

    @staticmethod
    def assert_lock_key(key):
        if key != ".holon-mirror/lease-v1":
            raise AssertionError("unexpected lock key")


class OssPublicationTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.source = fixture(self.root / TAG, TAG)
        self.server = OssFixture()
        expires = datetime.now(timezone.utc) + timedelta(hours=1)
        session = oidc.Session("fake-key", "fake-secret", "fake-session", expires)
        patches = ExitStack()
        self.addCleanup(patches.close)
        patches.enter_context(patch("scripts.release_mirror.oss.open_session", return_value=session))
        patches.enter_context(patch(
            "scripts.release_mirror.oss.http.client.HTTPSConnection", self.server.connection,
        ))
        self.env = {"HOLON_OSS_BUCKET": "fixture-bucket", "HOLON_OSS_REGION": "cn-hangzhou"}

    def run_publish(self, source=None, tag=TAG):
        with oss.open_oss(oidc.PRODUCTION, self.env) as origin:
            return publish(tag, PUBLISHED, source or self.source, origin)

    def test_create_conflict_and_repeated_publish_are_idempotent(self):
        self.server.fixed_conflict = True
        self.assertEqual(self.run_publish(), "advanced")
        self.assertEqual(self.server.objects[fixed_key(TAG, "install.sh")],
                         (self.source / "install.sh").read_bytes())
        self.assertEqual(self.server.writes.count(LATEST), 1)
        previous = dict(self.server.objects)
        self.assertEqual(self.run_publish(), "unchanged")
        self.assertEqual(self.server.objects, previous)
        self.assertEqual(self.server.writes.count(LATEST), 1)

    def test_wrong_existing_bytes_and_corrupt_readback_do_not_publish(self):
        key = fixed_key(TAG, "install.sh")
        self.server.objects[key] = b"wrong"
        with self.assertRaisesRegex(MirrorError, "does not match"):
            self.run_publish()
        self.assertEqual(self.server.objects[key], b"wrong")
        self.assertNotIn(LATEST, self.server.objects)
        self.server.objects.clear()
        self.server.corrupt_read = True
        with self.assertRaisesRegex(MirrorError, "read-back mismatch"):
            self.run_publish()
        self.assertNotIn(LATEST, self.server.objects)

    def test_two_writers_see_same_even_position_only_one_acquires(self):
        self.server.race = Barrier(2)
        older_tag = "v1.9.9"
        older = fixture(self.root / older_tag, older_tag)
        with ThreadPoolExecutor(max_workers=2) as pool:
            results = [pool.submit(self.run_publish), pool.submit(self.run_publish, older, older_tag)]
        outcomes = []
        for result in results:
            try:
                outcomes.append(result.result())
            except MirrorError as error:
                self.assertIn("another writer won", str(error))
                outcomes.append("blocked")
        self.assertCountEqual(outcomes, ["advanced", "blocked"])
        self.assertEqual(self.server.append_positions.count(2), 2)
        self.assertEqual(self.server.append_positions.count(3), 1)
        self.assertEqual(self.server.writes.count(LATEST), 1)

    def test_lost_pointer_receipt_confirms_by_readback_without_second_put(self):
        self.server.drop_pointer = "committed"
        self.assertEqual(self.run_publish(), "advanced")
        self.assertEqual(self.server.writes.count(LATEST), 1)
        self.assertEqual(self.server.length, 4)

    def test_pending_or_rejected_pointer_never_retries_or_releases(self):
        for case in ("pending", "rejected"):
            with self.subTest(case=case):
                self.server.drop_pointer = case
                with self.assertRaises(MirrorError):
                    self.run_publish()
                self.assertNotIn(LATEST, self.server.objects)
                self.assertEqual(self.server.length, 3)
                with self.assertRaisesRegex(MirrorError, "never taken over"):
                    self.run_publish()
                self.assertEqual(self.server.append_positions, [2])
                self.server.length, self.server.append_positions = 2, []

    def test_missing_control_object_is_not_created(self):
        self.server.length = None
        with self.assertRaisesRegex(MirrorError, "control object missing"):
            self.run_publish()
        self.assertEqual(self.server.append_positions, [])
        self.assertEqual(self.server.objects, {})

    def test_acquisition_without_own_receipt_does_not_authorize_writes(self):
        self.server.drop_acquire = True
        with self.assertRaisesRegex(MirrorError, "acquisition unconfirmed"):
            self.run_publish()
        self.assertEqual(self.server.length, 3)
        self.assertEqual(self.server.append_positions, [2])
        self.assertEqual(self.server.writes, [])

    def test_interruption_does_not_unlock(self):
        with self.assertRaises(KeyboardInterrupt):
            with oss.open_oss(oidc.PRODUCTION, self.env) as origin:
                origin.put_fixed(fixed_key(TAG, "install.sh"), self.source / "install.sh")
                raise KeyboardInterrupt
        self.assertEqual(self.server.length, 3)
        self.assertNotIn(LATEST, self.server.objects)


class OssSigningTest(unittest.TestCase):
    def test_wire_authorization_known_answers(self):
        # Fixed test credentials only. Expected signatures were generated with
        # OpenSSL over literal canonical requests, cross-checked against the
        # Alibaba OSS Python SDK V2 V4 rules (signer/v4.py @ df3759a0bf98).
        now = datetime(2026, 12, 7, 1, 2, 3, tzinfo=timezone.utc)
        session = oidc.Session(
            "fixture-key", "fixture-secret", "fixture-session-token",
            now + timedelta(hours=1),
        )
        client = oss.OssClient("fixture-bucket", "cn-hangzhou", "mirror/", session)
        conn = Mock()
        conn.getresponse.side_effect = [
            FixtureResponse(200, **{
                "x-oss-object-type": "Appendable",
                "x-oss-storage-class": "Standard",
                "x-oss-next-append-position": "2",
                "content-length": "2",
            }),
            FixtureResponse(200, **{"x-oss-next-append-position": "3"}),
            FixtureResponse(200),
        ]
        with patch.object(oss, "datetime") as clock, patch.object(
            oss.http.client, "HTTPSConnection", return_value=conn,
        ) as https:
            clock.now.return_value = now
            self.assertEqual(client.position(), 2)
            client.append(2)
            client.put("releases/v1.10.0/fixture asset+1.tar.gz", b"asset", 5, fixed=True)

        self.assertEqual(https.call_count, 3)
        for call in https.call_args_list:
            self.assertEqual(call.args[0], "fixture-bucket.oss-cn-hangzhou.aliyuncs.com")
        vectors = (
            ("HEAD", "/mirror/.holon-mirror/lease-v1", None,
             "79f2db4755ffb9ec73b765db5e4fd7e1e38502212def29b59c6f0651a2b53b9e"),
            ("POST", "/mirror/.holon-mirror/lease-v1?append&position=2", b"\n",
             "9b89dee7eb88dcb8e23c1456904d1e4bff5ef8d1064b49f51aed2f9bf4fbf43c"),
            ("PUT", "/mirror/releases/v1.10.0/fixture%20asset%2B1.tar.gz", b"asset",
             "bea9370229534d3537cce6e3673e7f8216854acdf8c0ec105604106531a648ec"),
        )
        self.assertEqual(conn.request.call_count, len(vectors))
        for request, (method, path, body, signature) in zip(conn.request.call_args_list, vectors):
            with self.subTest(method=method):
                self.assertEqual(request.args, (method, path))
                self.assertEqual(request.kwargs["body"], body)
                headers = request.kwargs["headers"]
                self.assertEqual(headers["x-oss-security-token"], "fixture-session-token")
                self.assertEqual(headers.get("x-oss-forbid-overwrite"), "true" if method == "PUT" else None)
                self.assertEqual(
                    headers["Authorization"],
                    "OSS4-HMAC-SHA256 Credential=fixture-key/"
                    f"20261207/cn-hangzhou/oss/aliyun_v4_request,Signature={signature}",
                )


class OidcTest(unittest.TestCase):
    def setUp(self):
        self.now = datetime(2026, 12, 7, tzinfo=timezone.utc)
        self.audience = "holon-cn-release-mirror"
        self.env = {
            "GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": REPO, "GITHUB_REF": MAIN,
            "GITHUB_REF_PROTECTED": "true",
            "GITHUB_WORKFLOW_REF": oidc.WORKFLOW_REF, "GITHUB_EVENT_NAME": "workflow_run",
            "ACTIONS_ID_TOKEN_REQUEST_URL": "https://fixture.actions.githubusercontent.com/token?api=1",
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "fake-request-token",
            "HOLON_OSS_OIDC_AUDIENCE": self.audience,
            "HOLON_OSS_OIDC_PROVIDER_ARN": "acs:ram::123:oidc-provider/test-provider",
            "HOLON_OSS_ROLE_ARN": "acs:ram::123:role/test-role",
            "HOLON_OSS_PROTECTED_READY": "1",
        }
        self.claims = {
            "iss": oidc.ISSUER, "aud": self.audience, "ref": MAIN, "repository": REPO,
            "environment": oidc.PRODUCTION, "workflow_ref": oidc.WORKFLOW_REF,
            "exp": int(self.now.timestamp()) + 600,
            "sub": f"repo:{REPO}:environment:{oidc.PRODUCTION}",
        }
        self.request = Mock()

    def token_response(self):
        data = base64.urlsafe_b64encode(json.dumps(self.claims).encode()).decode().rstrip("=")
        return {"value": f"test.{data}.signature"}

    def open(self, target=oidc.PRODUCTION):
        return oidc.open_session(self.env, target, request=self.request, clock=lambda: self.now)

    def test_exchange_uses_explicit_audience_and_short_lived_session(self):
        self.request.side_effect = [self.token_response(), {"Credentials": {
            "AccessKeyId": "fake-key", "AccessKeySecret": "sensitive-marker",
            "SecurityToken": "fake-session", "Expiration": "2026-12-07T00:45:00Z",
        }}]
        session = self.open()
        self.assertNotIn("sensitive-marker", repr(session))
        request, exchange = self.request.call_args_list
        self.assertEqual(parse_qs(urlsplit(request.args[2]).query)["audience"], [self.audience])
        self.assertEqual(exchange.args[:2], ("sts.aliyuncs.com", "POST"))
        rpc = parse_qs(urlsplit(exchange.args[2]).query)
        self.assertEqual(rpc["Action"], ["AssumeRoleWithOIDC"])
        self.assertEqual(rpc["Timestamp"], ["2026-12-07T00:00:00Z"])
        self.assertNotIn(self.token_response()["value"], exchange.args[2])
        form = parse_qs(exchange.args[4].decode())
        self.assertEqual(form["OIDCToken"], [self.token_response()["value"]])
        self.assertEqual(form["DurationSeconds"], ["2700"])

    def test_unprotected_non_main_and_wrong_workflow_do_not_request_token(self):
        for key in ("HOLON_OSS_PROTECTED_READY", "HOLON_OSS_OIDC_AUDIENCE",
                    "GITHUB_REF", "GITHUB_REF_PROTECTED", "GITHUB_WORKFLOW_REF"):
            with self.subTest(key=key), patch.dict(self.env, {key: "wrong"}):
                with self.assertRaises(MirrorError):
                    self.open()
        self.request.assert_not_called()

    def test_claim_mismatch_never_reaches_sts(self):
        for claim in ("sub", "aud", "environment", "ref", "workflow_ref"):
            with self.subTest(claim=claim), patch.dict(self.claims, {claim: "wrong"}):
                self.request.reset_mock()
                self.request.return_value = self.token_response()
                with self.assertRaisesRegex(MirrorError, "trusted claim"):
                    self.open()
                self.request.assert_called_once()

    def test_environment_routes_by_target_and_trigger(self):
        # Closed mapping mirroring the workflow's `environment:` expression.
        rehearsal = {
            "HOLON_OSS_REHEARSAL_OIDC_AUDIENCE": self.audience,
            "HOLON_OSS_REHEARSAL_OIDC_PROVIDER_ARN": "acs:ram::123:oidc-provider/test-provider",
            "HOLON_OSS_REHEARSAL_ROLE_ARN": "acs:ram::123:role/test-role",
            "HOLON_OSS_REHEARSAL_PROTECTED_READY": "1",
        }
        for event_name, target, environment, extra in (
            ("workflow_run", oidc.PRODUCTION, oidc.PRODUCTION, {}),
            ("workflow_dispatch", oidc.PRODUCTION, oidc.MANUAL, {}),
            ("workflow_run", oidc.REHEARSAL, oidc.REHEARSAL, rehearsal),
            ("workflow_dispatch", oidc.REHEARSAL, oidc.REHEARSAL, rehearsal),
        ):
            with self.subTest(trigger=event_name, target=target):
                self.request.reset_mock()
                with patch.dict(self.env, {**extra, "GITHUB_EVENT_NAME": event_name}), patch.dict(
                    self.claims, {"environment": environment,
                                  "sub": f"repo:{REPO}:environment:{environment}"},
                ):
                    self.request.side_effect = [self.token_response(), {"Credentials": {
                        "AccessKeyId": "fake-key", "AccessKeySecret": "s",
                        "SecurityToken": "fake-session", "Expiration": "2026-12-07T00:45:00Z",
                    }}]
                    self.open(target)
                    self.assertEqual(len(self.request.call_args_list), 2)
        for event_name, target in (("push", oidc.PRODUCTION), ("push", oidc.REHEARSAL),
                                   ("workflow_dispatch", "aliyun-oss-unlisted")):
            with self.subTest(rejected=(event_name, target)):
                self.request.reset_mock()
                with patch.dict(self.env, {"GITHUB_EVENT_NAME": event_name}):
                    with self.assertRaisesRegex(MirrorError, "unsupported mirror target or trigger"):
                        self.open(target)
                self.request.assert_not_called()

    def test_sts_rejects_failure_or_expiration_without_echoing_credentials(self):
        for reply in (ValueError("sensitive-marker"), {"Credentials": {
            "AccessKeyId": "fake-key", "AccessKeySecret": "sensitive-marker",
            "SecurityToken": "fake-session", "Expiration": "2026-12-07T00:00:00Z",
        }}):
            with self.subTest(expired=isinstance(reply, dict)):
                self.request.side_effect = [self.token_response(), reply]
                with self.assertRaises(MirrorError) as error:
                    self.open()
                self.assertNotIn("sensitive-marker", str(error.exception))

    def test_unknown_target_is_not_a_credential_or_endpoint(self):
        with patch("scripts.release_mirror.oss.open_session") as opener:
            with self.assertRaisesRegex(MirrorError, "no approved mirror adapter"):
                open_target("https://unrecognized.example")
            opener.assert_not_called()


class ClaimsOnlyTest(unittest.TestCase):
    def setUp(self):
        self.env = {
            "HOLON_RELEASE_MIRROR_CLAIMS_ONLY": "1",
            "HOLON_RELEASE_MIRROR_TARGET": "aliyun-oss-rehearsal",
            "HOLON_OSS_REHEARSAL_PROTECTED_READY": "1",
            "GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": REPO, "GITHUB_REF": MAIN,
            "GITHUB_REF_PROTECTED": "true", "GITHUB_WORKFLOW_REF": oidc.WORKFLOW_REF,
            "GITHUB_EVENT_NAME": "workflow_dispatch",
            "ACTIONS_ID_TOKEN_REQUEST_URL": "https://fixture.actions.githubusercontent.com/token?api=1",
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "fixture-request-credential",
        }
        self.expected = {
            "iss": "https://token.actions.githubusercontent.com", "aud": "holon-cn-release-mirror",
            "sub": "repo:holon-run/holon:environment:aliyun-oss-rehearsal",
            "ref": MAIN, "environment": "aliyun-oss-rehearsal", "workflow_ref": oidc.WORKFLOW_REF,
            "job_workflow_ref": oidc.WORKFLOW_REF, "workflow": "Stable Release Mirror",
            "repository": REPO, "repository_id": "123", "repository_owner_id": "456",
            "ref_type": "branch", "event_name": "workflow_dispatch",
        }
        self.claims = {
            **self.expected, "exp": int(datetime.now(timezone.utc).timestamp()) + 600,
            "jti": "fixture-jti", "Authorization": "Bearer fixture-secret",
            "unknown": {"credentials": "fixture-extra-secret"},
        }
        self.signature = "fixture-jwt-signature"

    def token(self):
        payload = base64.urlsafe_b64encode(json.dumps(self.claims).encode()).decode().rstrip("=")
        return f"eyJhbGciOiJSUzI1NiJ9.{payload}.{self.signature}"

    def run_claims(self, reply=None):
        request = Mock(return_value={"value": self.token()} if reply is None else reply)
        with ExitStack() as stack:
            for name in (
                "scripts.release_mirror.github.sync_release", "scripts.release_mirror.github.open_target",
                "scripts.release_mirror.oss.open_oss", "scripts.release_mirror.oss.open_session",
                "http.client.HTTPSConnection",
            ):
                stack.enter_context(patch(name, side_effect=AssertionError(f"unexpected call: {name}")))
            stack.enter_context(patch.dict("os.environ", self.env, clear=True))
            stack.enter_context(patch.object(oidc, "json_request", request))
            stdout = stack.enter_context(redirect_stdout(io.StringIO()))
            stderr = stack.enter_context(redirect_stderr(io.StringIO()))
            status = mirror_main()
        return status, stdout.getvalue(), stderr.getvalue(), request

    def test_projects_only_allowed_fields_and_never_opens_cloud(self):
        status, stdout, stderr, request = self.run_claims()
        self.assertEqual((status, stderr), (0, ""))
        self.assertEqual(len(stdout.splitlines()), 1)
        self.assertEqual(json.loads(stdout), self.expected)
        request.assert_called_once_with("fixture.actions.githubusercontent.com", "GET",
                                        "/token?api=1&audience=holon-cn-release-mirror",
                                        {"Authorization": "Bearer fixture-request-credential"})

    def test_observes_nondefault_subject_without_fabricating_optional_claims(self):
        del self.claims["job_workflow_ref"]
        self.claims["sub"] = "repo:holon-run/holon:custom:observed"
        status, stdout, stderr, _ = self.run_claims()
        self.assertEqual((status, stderr), (0, ""))
        observed = json.loads(stdout)
        self.assertNotIn("job_workflow_ref", observed)
        self.assertEqual(observed["sub"], "repo:holon-run/holon:custom:observed")

    def test_wrong_target_trigger_or_missing_runner_inputs_fail_before_token_request(self):
        for key, value in (
            ("HOLON_RELEASE_MIRROR_TARGET", "aliyun-oss"),
            ("HOLON_RELEASE_MIRROR_TARGET", ""),
            ("GITHUB_EVENT_NAME", "workflow_run"),
            ("GITHUB_REF_PROTECTED", "false"),
            ("HOLON_OSS_REHEARSAL_PROTECTED_READY", ""),
            ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", ""),
            ("ACTIONS_ID_TOKEN_REQUEST_URL", "https://example.com/token"),
            ("HOLON_RELEASE_MIRROR_CLAIMS_ONLY", ""),
        ):
            with self.subTest(key=key, value=value), patch.dict(self.env, {key: value}):
                status, stdout, stderr, request = self.run_claims()
                self.assertEqual((status, stdout), (1, ""))
                self.assertTrue(stderr.startswith("OIDC: "))
                request.assert_not_called()

    def test_invalid_claims_never_print_partial_output_or_open_cloud(self):
        for key, value in (
            ("aud", "unexpected-audience"),
            ("environment", "aliyun-oss"),
            ("exp", 0),
            ("workflow", {"credential": "fixture-secret"}),
            ("workflow", "Bearer fixture-request-credential"),
            ("sub", self.signature),
            ("ref_type", "branch\nfixture-secret"),
        ):
            with self.subTest(key=key), patch.dict(self.claims, {key: value}):
                status, stdout, stderr, request = self.run_claims()
                self.assertEqual((status, stdout), (1, ""))
                self.assertTrue(stderr.startswith("OIDC: "))
                self.assertNotIn("fixture-", stderr)
                request.assert_called_once()

    def test_missing_subject_and_malformed_token_fail_without_output(self):
        del self.claims["sub"]
        for reply in (None, {}, {"value": "malformed-fixture-token"}):
            with self.subTest(reply=reply):
                status, stdout, stderr, request = self.run_claims(reply)
                self.assertEqual((status, stdout), (1, ""))
                self.assertNotIn("fixture-", stderr)
                request.assert_called_once()


def digest(content):
    return hashlib.sha256(content).hexdigest()


def fixture(directory, tag):
    directory.mkdir()
    dmg = f"Holon-{tag[1:]}.dmg"
    android = f"holon-android-{tag}"
    names = (
        "holon-linux-amd64.tar.gz", "holon-darwin-amd64.tar.gz", "holon-darwin-arm64.tar.gz",
        dmg, f"{android}.apk", f"{android}.aab", f"{android}.json",
    )
    for name in (*names, "install.sh", "appcast.xml"):
        (directory / name).write_bytes(f"original bytes: {tag} {name}\n".encode())

    def checksum(filename, rows):
        (directory / filename).write_text(
            "".join(f"{digest((directory / name).read_bytes())}  {path}\n" for name, path in rows),
            encoding="utf-8",
        )

    checksum("checksums.txt", [(name, f"./{name}") for name in names])
    checksum("install.sh.sha256", [("install.sh", "dist-artifacts/install.sh")])
    checksum(f"{dmg}.sha256", [(dmg, f"dist/{dmg}")])
    checksum(f"{android}.sha256", [(f"{android}.{ext}", f"{android}.{ext}") for ext in ("apk", "aab", "json")])
    return directory


class FixtureTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.target = self.root / "mirror"
        self.origin = LocalOrigin(self.target)
        self.source = fixture(self.root / TAG, TAG)
        self.latest = self.target / LATEST

    def manifest(self, tag=TAG):
        path = self.target / f"releases/download/{tag}/manifest.json"
        return path.read_bytes()

    def publish(self, tag=TAG, origin=None):
        return publish(tag, PUBLISHED, self.root / tag, origin or self.origin)

    def test_publishes_original_bytes_and_exact_manifest_contract(self):
        self.assertFalse(self.latest.exists())
        self.assertEqual(self.publish(), "advanced")
        manifest_bytes = self.manifest()
        manifest = json.loads(manifest_bytes)
        self.assertEqual(set(manifest), {"schema_version", "tag", "published_at", "assets"})
        self.assertEqual((manifest["schema_version"], manifest["tag"], manifest["published_at"]), (1, TAG, PUBLISHED))
        names = {
            "Holon-1.10.0.dmg": ("dmg", "macos", "universal"),
            "Holon-1.10.0.dmg.sha256": ("checksum", "macos", "universal"),
            "checksums.txt": ("checksum", "any", "any"),
            "holon-android-v1.10.0.apk": ("apk", "android", "any"),
            "holon-android-v1.10.0.sha256": ("checksum", "android", "any"),
            "holon-darwin-amd64.tar.gz": ("cli", "macos", "amd64"),
            "holon-darwin-arm64.tar.gz": ("cli", "macos", "arm64"),
            "holon-linux-amd64.tar.gz": ("cli", "linux", "amd64"),
            "install.sh": ("installer", "any", "any"),
            "install.sh.sha256": ("checksum", "any", "any"),
        }
        self.assertEqual([entry["name"] for entry in manifest["assets"]], sorted(names))
        fixed = self.target / "releases" / "download" / TAG
        self.assertEqual({file.name for file in fixed.iterdir()}, names.keys() | {"manifest.json"})
        for entry in manifest["assets"]:
            name = entry["name"]
            original = (self.source / name).read_bytes()
            self.assertEqual((fixed / name).read_bytes(), original)
            self.assertEqual(set(entry), {"name", "kind", "platform", "arch", "size", "sha256"})
            self.assertEqual((entry["kind"], entry["platform"], entry["arch"]), names[name])
            self.assertEqual((entry["size"], entry["sha256"]), (len(original), digest(original)))
        self.assertEqual(json.loads(self.latest.read_bytes()), {
            "schema_version": 1, "tag": TAG, "manifest_sha256": digest(manifest_bytes)
        })
        self.assertFalse((self.target / "latest.json").exists())

    def test_late_older_version_backfills_without_replacing_latest(self):
        older = "v1.9.9"
        fixture(self.root / older, older)
        self.publish()
        old_pointer = self.latest.read_bytes()
        self.assertEqual(self.publish(older), "backfilled")
        self.assertEqual(self.latest.read_bytes(), old_pointer)
        self.assertEqual(json.loads(self.manifest(older))["tag"], older)

    def test_missing_asset_or_sha_mismatch_cannot_change_existing_latest(self):
        self.publish()
        pointer = self.latest.read_bytes()
        new = "v2.0.0"
        source = fixture(self.root / new, new)
        asset = source / "install.sh"
        asset.unlink()
        with self.assertRaisesRegex(MirrorError, "missing"):
            self.publish(new)
        asset.write_bytes(b"wrong")
        with self.assertRaisesRegex(MirrorError, "SHA-256 mismatch"):
            self.publish(new)
        self.assertEqual(self.latest.read_bytes(), pointer)
        self.assertFalse((self.target / f"releases/download/{new}").exists())

    def test_first_corrupt_release_does_not_create_latest(self):
        (self.source / "checksums.txt").unlink()
        with self.assertRaises(MirrorError):
            self.publish()
        self.assertFalse(self.latest.exists())
        self.assertFalse(self.target.exists())

    def test_retry_after_partial_upload_and_same_version_is_idempotent(self):
        self.publish()
        before = self.latest.read_bytes()
        new = "v2.0.0"
        fixture(self.root / new, new)
        real_put = self.origin.put_fixed

        def partial(key, source):
            if source.name == "install.sh":
                raise OSError("fixture stopped after partial copy")
            real_put(key, source)

        with patch.object(self.origin, "put_fixed", side_effect=partial):
            with self.assertRaises(OSError):
                self.publish(new)
        self.assertEqual(self.latest.read_bytes(), before)
        with self.assertRaises(FileNotFoundError):
            self.manifest(new)
        self.assertTrue((self.target / fixed_key(new, "checksums.txt")).exists())
        self.assertEqual(self.publish(new), "advanced")
        after = self.latest.stat().st_ino
        self.assertEqual(self.publish(new), "unchanged")
        self.assertEqual(self.latest.stat().st_ino, after)
        self.assertNotEqual(self.latest.read_bytes(), before)

    def test_immutable_conflict_and_bad_origin_readback_cannot_advance(self):
        self.publish()
        before = self.latest.read_bytes()
        new = "v2.0.0"
        source = fixture(self.root / new, new)
        fixed = self.target / fixed_key(new, "install.sh")
        fixed.parent.mkdir()
        fixed.write_bytes(b"nonmatching immutable bytes")
        with self.assertRaisesRegex(MirrorError, "immutable object conflict"):
            self.publish(new)
        self.assertEqual(fixed.read_bytes(), b"nonmatching immutable bytes")
        fixed.unlink()
        readback = self.origin.fingerprint
        with patch.object(self.origin, "fingerprint", side_effect=lambda key: (
            (1, "x" * 64) if key == fixed_key(new, "install.sh") else readback(key)
        )):
            with self.assertRaisesRegex(MirrorError, "read-back mismatch"):
                self.publish(new)
        self.assertEqual(self.latest.read_bytes(), before)
        self.assertFalse((fixed.parent / "manifest.json").exists())
        self.assertEqual(fixed.read_bytes(), (source / "install.sh").read_bytes())

    def test_same_tag_with_different_manifest_is_rejected(self):
        self.publish()
        pointer = self.latest.read_bytes()
        manifest = self.manifest()
        with self.assertRaisesRegex(MirrorError, "immutable object conflict at manifest.json"):
            publish(TAG, "2026-12-01T00:00:00Z", self.source, self.origin)
        self.assertEqual(self.latest.read_bytes(), pointer)
        self.assertEqual(self.manifest(), manifest)

    def test_unknown_commit_reads_back_under_lock_without_blind_retry(self):
        real_writer = self.origin.pointer_writer
        for applied in (False, True):
            with self.subTest(applied=applied):
                calls = []

                @contextmanager
                def losing_receipt():
                    with real_writer() as writer:
                        real_replace = writer.replace

                        def replace(content):
                            calls.append(content)
                            if applied:
                                real_replace(content)
                            raise UnknownCommit

                        with patch.object(writer, "replace", side_effect=replace):
                            yield writer

                with patch.object(self.origin, "pointer_writer", side_effect=losing_receipt):
                    if applied:
                        self.assertEqual(self.publish(), "advanced")
                        self.assertTrue(self.latest.exists())
                    else:
                        with self.assertRaisesRegex(MirrorError, "outcome not confirmed"):
                            self.publish()
                        self.assertFalse(self.latest.exists())
                self.assertEqual(len(calls), 1)

    def test_pointer_authority_is_scoped_exclusive_and_expires(self):
        for key in (LATEST, "latest.json", "../latest.json", f"releases/download/{TAG}/appcast.xml"):
            with self.subTest(key=key):
                with self.assertRaisesRegex(MirrorError, "uploader"):
                    self.origin.put_fixed(key, self.source / "install.sh")
        with self.origin.pointer_writer() as writer:
            with self.assertRaisesRegex(MirrorError, "exclusive pointer writer unavailable"):
                self.publish()
            self.assertIsNone(writer.read())
        with self.assertRaisesRegex(MirrorError, "authority expired"):
            writer.replace(b"former writer")
        self.assertFalse(self.latest.exists())
        self.assertEqual(self.publish(), "advanced")

    def test_cache_control_distinguishes_success_pointer_and_negative_responses(self):
        expected = "public, max-age=31536000, immutable"
        for key in (f"releases/download/{TAG}/manifest.json", f"releases/download/{TAG}/install.sh"):
            self.assertEqual(response_cache_control(key, 404), "no-store")
            self.assertEqual(response_cache_control(key, 200), expected)
            self.assertEqual(response_cache_control(key, 206), expected)
        for status in (200, 304):
            self.assertEqual(response_cache_control(LATEST, status), "public, no-cache, max-age=0, must-revalidate")
        self.assertEqual(response_cache_control(LATEST, 404), "no-store")
        self.assertEqual(response_cache_control("latest.json", 200), "no-store")

    def test_origin_responses_expose_new_asset_after_a_miss_and_revalidate_pointer(self):
        read = self.origin.public_read
        fixed = f"releases/download/{TAG}/manifest.json"
        self.assertEqual(read(fixed), (404, {"Cache-Control": "no-store"}, b""))
        self.assertEqual(read(LATEST), (404, {"Cache-Control": "no-store"}, b""))
        self.publish()
        status, immutable, previous_manifest = read(fixed)
        self.assertEqual(status, 200)
        self.assertEqual(immutable["Cache-Control"], "public, max-age=31536000, immutable")
        status, initial, pointer = read(LATEST)
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(pointer)["manifest_sha256"], digest(previous_manifest))
        self.assertEqual(read(LATEST, initial["ETag"]), (304, initial, b""))

        new = "v2.0.0"
        fixture(self.root / new, new)
        self.publish(new)
        status, current, pointer = read(LATEST, initial["ETag"])
        self.assertEqual(status, 200)
        self.assertEqual(current["Cache-Control"], "public, no-cache, max-age=0, must-revalidate")
        self.assertNotEqual(current["ETag"], initial["ETag"])
        self.assertEqual(json.loads(pointer)["tag"], new)
        self.assertEqual(read(fixed), (200, immutable, previous_manifest))
        self.assertEqual(read("latest.json"), (404, {"Cache-Control": "no-store"}, b""))


class SourceTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.staged = {
            file.name: file.read_bytes() for file in fixture(root / "upstream", TAG).iterdir()
        }
        self.target = root / "mirror"
        self.event = {"repository": {"full_name": REPO}, "inputs": {"tag": TAG}}
        self.run = {
            "id": 42, "run_attempt": 2, "path": ".github/workflows/release.yml",
            "status": "completed", "conclusion": "success", "head_sha": COMMIT,
            "head_branch": TAG, "event": "push", "repository": {"full_name": REPO},
            "head_repository": {"full_name": REPO},
        }
        self.auto = {"repository": {"full_name": REPO}, "action": "completed", "workflow_run": copy.deepcopy(self.run)}
        self.jobs = [{"jobs": [{"name": PUBLISH_JOB, "conclusion": "success", "steps": [{
            "name": PUBLISH_JOB, "conclusion": "success", "started_at": "2026-11-30T23:19:17Z",
            "completed_at": "2026-11-30T23:19:32Z",
        }]}]}]
        self.release = {"id": 31, "published_at": PUBLISHED, "tag_name": TAG, "draft": False, "prerelease": False,
                        "assets": [{"id": i, "name": name, "size": len(data), "state": "uploaded",
                                    "digest": f"sha256:{digest(data)}"}
                                   for i, (name, data) in enumerate(self.staged.items(), 1)]}
        self.by_id = {i: data for i, data in enumerate(self.staged.values(), 1)}
        self.api = GitHub()
        self.api.request = Mock(side_effect=self.request)
        self.open = Mock(side_effect=lambda _: nullcontext(LocalOrigin(self.target)))

    def request(self, route, *flags, destination=None):
        if route == f"git/ref/tags/{TAG}":
            return {"object": {"type": "tag", "sha": "b" * 40}}
        if route == f"git/tags/{'b' * 40}":
            return {"object": {"type": "commit", "sha": COMMIT}}
        if route == "actions/runs/42/attempts/2":
            return self.run
        if route == "actions/runs/42/attempts/2/jobs":
            self.assertEqual(flags, ("--paginate", "--slurp"))
            return self.jobs
        if route == f"releases/tags/{TAG}":
            return copy.deepcopy(self.release)
        if route.startswith("releases/assets/"):
            self.assertEqual(flags, ("--header", "Accept: application/octet-stream"))
            destination.write(self.by_id[int(route.rsplit("/", 1)[1])])
            return None
        self.fail(f"unexpected route: {route}")

    def run_sync(self, automatic=False, target="fixture", opener=None, ref=MAIN):
        event_name = "workflow_run" if automatic else "workflow_dispatch"
        return sync_release(event_name, ref, self.auto if automatic else self.event, target,
                            self.api, opener or self.open)

    def test_auto_pins_run_attempt_tag_commit_and_published_release(self):
        self.assertEqual(self.run_sync(automatic=True), (TAG, "advanced"))
        self.assertEqual(json.loads((self.target / LATEST).read_bytes())["tag"], TAG)

    def test_manual_exact_tag_reruns_same_pipeline(self):
        self.assertEqual(self.run_sync(), (TAG, "advanced"))
        self.assertEqual(self.run_sync(), (TAG, "unchanged"))
        self.assertFalse(any(call.args[0].startswith("actions/") for call in self.api.request.call_args_list))

    def test_claims_only_disabled_uses_regular_production_entrypoint(self):
        event_path = self.target.parent / "event.json"
        event_path.write_text(json.dumps(self.event), encoding="utf-8")
        for mode in ({}, {"HOLON_RELEASE_MIRROR_CLAIMS_ONLY": "0"}):
            self.open.reset_mock()
            env = {
                "HOLON_RELEASE_MIRROR_TARGET": "aliyun-oss", "GITHUB_EVENT_NAME": "workflow_dispatch",
                "GITHUB_EVENT_PATH": str(event_path), "GITHUB_REF": MAIN, **mode,
            }
            with patch.dict("os.environ", env, clear=True), patch(
                "scripts.release_mirror.github.GitHub", return_value=self.api,
            ), patch("scripts.release_mirror.github.open_target", self.open), redirect_stdout(io.StringIO()):
                self.assertEqual(mirror_main(), 0)
            self.open.assert_called_once_with("aliyun-oss")

    def test_no_target_and_nonstable_or_unsuccessful_auto_need_no_access(self):
        self.assertIn("no mirror target", self.run_sync(target="")[1])
        self.auto["workflow_run"]["conclusion"] = "failure"
        self.assertIn("did not succeed", self.run_sync(automatic=True)[1])
        self.auto["workflow_run"]["conclusion"] = "success"
        self.auto["workflow_run"]["head_branch"] = "v2.0.0-beta.20261207"
        self.assertIn("not a stable tag", self.run_sync(automatic=True)[1])
        self.api.request.assert_not_called()
        self.open.assert_not_called()

    def test_draft_and_prerelease_on_stable_shaped_tag_do_not_write(self):
        for field in ("draft", "prerelease"):
            with self.subTest(field=field):
                self.release[field] = True
                self.assertIn("not public and stable", self.run_sync()[1])
                self.release[field] = False
        self.open.assert_not_called()
        self.assertFalse(self.target.exists())

    def test_ref_run_commit_publish_step_and_timestamp_mismatches_fail_closed(self):
        with self.assertRaisesRegex(MirrorError, "must run on main"):
            self.run_sync(ref="refs/heads/feature")
        self.run["run_attempt"] = 1
        with self.assertRaisesRegex(MirrorError, "run/attempt"):
            self.run_sync(automatic=True)
        self.run["run_attempt"] = 2
        self.run["head_sha"] = self.auto["workflow_run"]["head_sha"] = "c" * 40
        with self.assertRaisesRegex(MirrorError, "tag commit"):
            self.run_sync(automatic=True)
        self.run["head_sha"] = self.auto["workflow_run"]["head_sha"] = COMMIT
        step = self.jobs[0]["jobs"][0]["steps"][0]
        step["conclusion"] = "skipped"
        with self.assertRaisesRegex(MirrorError, "publish step"):
            self.run_sync(automatic=True)
        step["conclusion"] = "success"
        self.release["published_at"] = "2026-12-01T00:00:00Z"
        with self.assertRaisesRegex(MirrorError, "outside the upstream publish step"):
            self.run_sync(automatic=True)
        self.open.assert_not_called()

    def test_actions_runtime_does_not_import_local_fixture(self):
        package = "scripts.release_mirror"
        fixture_module = f"{package}.local"
        modules = Path(__file__).resolve().parents[1] / "scripts" / "release_mirror"
        for module in sorted(modules.glob("*.py")):
            if module.stem == "local":
                continue
            with self.subTest(module=module.name):
                for node in ast.walk(ast.parse(module.read_bytes())):
                    if isinstance(node, ast.Import):
                        imports = {alias.name for alias in node.names}
                    elif isinstance(node, ast.ImportFrom):
                        base = resolve_name("." * node.level + (node.module or ""), package)
                        imports = {base, *(f"{base}.{alias.name}" for alias in node.names)}
                    else:
                        continue
                    self.assertNotIn(fixture_module, imports)

    def test_configured_workflow_fails_without_approved_adapter_before_download(self):
        event_path = self.target.parent / "event.json"
        event_path.write_text(json.dumps(self.event), encoding="utf-8")
        target = self.target.with_name("synthetic-target-marker")
        env = {
            "HOLON_RELEASE_MIRROR_TARGET": str(target),
            "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GITHUB_EVENT_PATH": str(event_path),
            "GITHUB_REF": MAIN,
        }
        with patch.dict("os.environ", env, clear=True), patch(
            "scripts.release_mirror.github.GitHub", return_value=self.api,
        ), redirect_stdout(io.StringIO()) as output:
            self.assertEqual(mirror_main(), 1)
        self.assertIn("no approved mirror adapter; no credentials or writes attempted", output.getvalue())
        self.assertNotIn(target.name, output.getvalue())
        self.assertFalse(any(call.args[0].startswith("releases/assets/") for call in self.api.request.call_args_list))
        self.assertFalse(target.exists())

    def test_missing_metadata_or_download_digest_prevents_writes(self):
        asset = next(asset for asset in self.release["assets"] if asset["name"] == "install.sh")
        self.release["assets"].remove(asset)
        with self.assertRaisesRegex(MirrorError, "missing required"):
            self.run_sync()
        self.open.assert_not_called()
        self.release["assets"].append(asset)
        self.by_id[asset["id"]] = b"wrong bytes"
        with self.assertRaisesRegex(MirrorError, "do not match Release metadata"):
            self.run_sync()
        self.assertFalse(self.target.exists())

    def test_release_metadata_changed_during_download_prevents_writes(self):
        real_release = self.api.release
        with patch.object(self.api, "release", side_effect=[real_release(TAG), {
            **real_release(TAG), "id": 99,
        }]):
            with self.assertRaisesRegex(MirrorError, "changed during staging"):
                self.run_sync()
        self.assertFalse(self.target.exists())

    def test_gh_failure_never_replays_transport_details(self):
        with patch("scripts.release_mirror.github.subprocess.run", side_effect=subprocess.CalledProcessError(
            1, ["gh"], stderr=b"synthetic-redaction-marker",
        )) as command:
            with self.assertRaisesRegex(MirrorError, "request failed") as caught:
                GitHub().release(TAG)
        self.assertNotIn("synthetic-redaction-marker", str(caught.exception))
        self.assertTrue(caught.exception.__suppress_context__)
        self.assertEqual(command.call_args.kwargs["stderr"], subprocess.DEVNULL)
