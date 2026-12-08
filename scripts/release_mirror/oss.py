"""Alibaba Cloud OSS transport and append-position publication lock."""

import hashlib
import hmac
import http.client
import os
import re
from contextlib import contextmanager
from datetime import datetime, timezone
from urllib.parse import quote

from .oidc import HTTP_TIMEOUT, PRODUCTION, open_session
from .sync import (
    LATEST, MirrorError, UnknownCommit, fingerprint, is_fixed_key, read_pointer,
    response_cache_control,
)


LEASE = ".holon-mirror/lease-v1"
MAX_POINTER = 4096


class Conflict(Exception):
    """OSS declined a create or append at the supplied position."""


def signed_headers(method, bucket, key, query, region, session, now, headers):
    stamp = now.strftime("%Y%m%dT%H%M%SZ")
    headers = {
        **headers,
        "x-oss-content-sha256": "UNSIGNED-PAYLOAD",
        "x-oss-date": stamp,
        "x-oss-security-token": session.token,
    }
    signed = {
        k: v for k, v in headers.items()
        if k.startswith("x-oss-") or k in {"content-type", "content-md5"}
    }
    canonical = "\n".join((
        method, quote(f"/{bucket}/{key}", safe="/"), query,
        "".join(f"{k}:{v.strip()}\n" for k, v in sorted(signed.items())),
        "", "UNSIGNED-PAYLOAD",
    ))
    scope = f"{stamp[:8]}/{region}/oss/aliyun_v4_request"
    algorithm = "OSS4-HMAC-SHA256"
    string_to_sign = "\n".join(
        (algorithm, stamp, scope, hashlib.sha256(canonical.encode()).hexdigest())
    )
    signing_key = ("aliyun_v4" + session.secret).encode()
    for value in scope.split("/"):
        signing_key = hmac.digest(signing_key, value.encode(), "sha256")
    signature = hmac.digest(signing_key, string_to_sign.encode(), "sha256").hex()
    headers["Authorization"] = f"{algorithm} Credential={session.key_id}/{scope},Signature={signature}"
    return headers


class OssClient:
    def __init__(self, bucket, region, prefix, session):
        self.bucket, self.region, self.prefix, self.session = bucket, region, prefix, session
        self.host = f"{bucket}.oss-{region}.aliyuncs.com"

    @contextmanager
    def call(self, method, key, *, query="", headers=None, body=None):
        now = datetime.now(timezone.utc)
        self.session.require_live(now)
        key = self.prefix + key
        path = "/" + quote(key, safe="/") + ("?" + query if query else "")
        headers = signed_headers(method, self.bucket, key, query, self.region, self.session, now, headers or {})
        conn = http.client.HTTPSConnection(self.host, timeout=HTTP_TIMEOUT)
        mutation = method in {"PUT", "POST"}
        try:
            conn.request(method, path, body=body, headers=headers)
            with conn.getresponse() as response:
                if mutation and response.status >= 500:
                    raise UnknownCommit()
                if mutation and response.status == 409:
                    raise Conflict()
                if response.status != 200 and not (not mutation and response.status == 404):
                    raise MirrorError("OSS: operation rejected; check origin configuration and role permissions")
                yield response
        except (OSError, http.client.HTTPException):
            if mutation:
                raise UnknownCommit() from None
            raise MirrorError("OSS: origin read failed") from None
        finally:
            conn.close()

    def position(self):
        with self.call("HEAD", LEASE) as response:
            if response.status == 404:
                raise MirrorError("OSS lease: control object missing; no automatic initialization")
            position = response.getheader("x-oss-next-append-position", "")
            if (
                response.getheader("x-oss-object-type") != "Appendable"
                or response.getheader("x-oss-sealed-time") is not None
                or response.getheader("x-oss-storage-class") != "Standard"
                or not re.fullmatch(r"[0-9]{1,12}", position)
                or response.getheader("Content-Length") != position
            ):
                raise MirrorError("OSS lease: invalid appendable control object")
            return int(position)

    def append(self, position):
        with self.call(
            "POST", LEASE, query=f"append&position={position}", body=b"\n",
            headers={"content-length": "1", "content-type": "application/octet-stream"},
        ) as response:
            if response.getheader("x-oss-next-append-position") != str(position + 1):
                raise UnknownCommit()

    def pointer(self):
        with self.call("GET", LATEST) as response:
            if response.status == 404:
                return None
            content = response.read(MAX_POINTER + 1)
            if len(content) > MAX_POINTER or response.getheader("Content-Length") != str(len(content)):
                raise MirrorError("OSS: invalid origin pointer length")
            return content

    def put(self, key, body, size, *, fixed):
        headers = {
            "content-length": str(size),
            "content-type": "application/json" if key.endswith(".json") else "application/octet-stream",
            "cache-control": response_cache_control(key, 200),
        }
        if fixed:
            headers["x-oss-forbid-overwrite"] = "true"
        with self.call("PUT", key, headers=headers, body=body):
            pass


class OssPointerWriter:
    def __init__(self, origin):
        self.origin = origin
        self.current = None
        self.candidate = None
        self.initialized = False

    def read(self):
        self.origin.require_lease()
        data = self.origin.client.pointer()
        if not self.initialized:
            self.initialized = True
            self.current = data
        elif self.candidate is not None and data == self.candidate:
            self.origin.uncertain = False
        return data

    def replace(self, content):
        self.origin.require_lease()
        if not self.initialized or self.candidate is not None or len(content) > MAX_POINTER:
            raise MirrorError("OSS: pointer write requires one comparison and one candidate per lease")
        _, version = read_pointer(content)
        if self.current is not None and version <= read_pointer(self.current)[1]:
            raise MirrorError("OSS: refusing a non-increasing pointer")
        self.candidate = content
        # A failed/unknown PUT or a failed read-back never frees the lease. A
        # matching read-back is conclusive here: no other writer holds the lease
        # and this writer could only have sent one PUT of a strictly newer tag.
        self.origin.uncertain = True
        try:
            self.origin.client.put(LATEST, content, len(content), fixed=False)
        except Conflict:
            raise MirrorError("OSS: pointer write rejected; inspect the origin lease") from None


class OssOrigin:
    def __init__(self, client):
        self.client = client
        self.position = None
        self.uncertain = False
        self.writer_given = False

    def require_lease(self):
        if self.position is None:
            raise MirrorError("OSS lease: publication requires an active lease")

    def acquire(self):
        pos = self.client.position()
        if pos % 2:
            raise MirrorError("OSS lease: held or abandoned; never taken over automatically")
        try:
            self.client.append(pos)
        except Conflict:
            raise MirrorError("OSS lease: another writer won; no publication attempted") from None
        except UnknownCommit:
            raise MirrorError("OSS lease: acquisition unconfirmed; no publication attempted") from None
        self.position = pos + 1

    def release(self):
        pos, self.position = self.position, None  # Disarm before any release attempt.
        if pos is None or self.uncertain:
            return
        try:
            self.client.append(pos)
        except (Conflict, UnknownCommit):
            raise MirrorError("OSS lease: release unconfirmed; inspect the origin before retrying") from None

    def put_fixed(self, key, source):
        if not is_fixed_key(key):
            raise MirrorError("OSS: fixed write outside the release asset contract")
        if self.position is None:
            self.acquire()
        expected = fingerprint(source)
        # Check under the same server-side lease as all publication writes.
        # The create-only header is also required; a GET alone is not a CAS.
        current = self.fingerprint(key)
        if current is None:
            self.uncertain = True
            try:
                with source.open("rb") as file:
                    self.client.put(key, file, expected[0], fixed=True)
                self.uncertain = False
                return  # sync.publish verifies every stored byte before the pointer write.
            except Conflict:
                self.uncertain = False
                current = self.fingerprint(key)
            except UnknownCommit:
                raise MirrorError("OSS: fixed upload unconfirmed; pointer not written") from None
        if current != expected:
            raise MirrorError("OSS: existing fixed object does not match the staged bytes")

    def fingerprint(self, key):
        if not is_fixed_key(key):
            raise MirrorError("OSS: read-back outside the release asset contract")
        with self.client.call("GET", key) as response:
            if response.status == 404:
                return None
            size, sha = 0, hashlib.sha256()
            while chunk := response.read(1024 * 1024):
                size += len(chunk)
                sha.update(chunk)
            if response.getheader("Content-Length") != str(size):
                raise MirrorError("OSS: incomplete fixed object read-back")
            return size, sha.hexdigest()

    @contextmanager
    def pointer_writer(self):
        self.require_lease()
        if self.writer_given:
            raise MirrorError("OSS: only one pointer writer per publication lease")
        self.writer_given = True
        yield OssPointerWriter(self)


@contextmanager
def open_oss(environment, env=None):
    env = os.environ if env is None else env
    namespace = "HOLON_OSS_" if environment == PRODUCTION else "HOLON_OSS_REHEARSAL_"
    bucket = env.get(namespace + "BUCKET", "")
    region = env.get(namespace + "REGION", "")
    prefix = env.get(namespace + "PREFIX", "")
    if (
        not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,61}[a-z0-9]", bucket)
        or not re.fullmatch(r"[a-z]{2}(?:-[a-z0-9]+)+", region)
        or len(prefix) > 160
        or (prefix and not all(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]*", part)
                               for part in prefix.split("/")))
    ):
        raise MirrorError("OSS: invalid bucket, region or prefix configuration")
    session = open_session(env, environment)
    origin = OssOrigin(OssClient(bucket, region, prefix + "/" if prefix else "", session))
    try:
        yield origin
    except Exception:
        # Known pre-commit failures may release; uncertain writes must not.
        # Do not mask the original failure if release also fails.
        try:
            origin.release()
        except MirrorError:
            pass
        raise
    else:
        origin.release()
