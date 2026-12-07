import ast
import copy
import hashlib
import io
import json
import subprocess
import tempfile
import unittest
from contextlib import contextmanager, nullcontext, redirect_stdout
from importlib.util import resolve_name
from pathlib import Path
from unittest.mock import Mock, patch

from scripts.release_mirror.github import GitHub, sync_release
from scripts.release_mirror.github import main as mirror_main
from scripts.release_mirror.local import LocalOrigin
from scripts.release_mirror.sync import (
    LATEST, MirrorError, UnknownCommit, fixed_key, publish, response_cache_control,
)


TAG = "v1.10.0"
PUBLISHED = "2026-11-30T23:19:30Z"
REPO = "holon-run/holon"
MAIN = "refs/heads/main"
COMMIT = "a" * 40
PUBLISH_JOB = "Publish GitHub release"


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
