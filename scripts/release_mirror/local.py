"""Private filesystem fixture for the origin contract; never used by Actions."""

import fcntl
import hashlib
import os
import shutil
import tempfile
from contextlib import contextmanager, suppress

from .sync import LATEST, MirrorError, fingerprint, is_fixed_key, response_cache_control


@contextmanager
def temporary_sibling(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as pending:
        try:
            yield pending
        finally:
            with suppress(FileNotFoundError):
                os.unlink(pending.name)


class LocalPointerWriter:
    def __init__(self, path):
        self._path = path
        self._active = True

    def _check(self):
        if not self._active:
            raise MirrorError("target gate: pointer write authority expired")

    def read(self):
        self._check()
        try:
            return self._path.read_bytes()
        except FileNotFoundError:
            return None

    def replace(self, content):
        self._check()
        with temporary_sibling(self._path) as pending:
            pending.write(content)
            pending.close()
            os.replace(pending.name, self._path)


class LocalOrigin:
    """Only for a private fixture root; all writers must use this adapter."""

    def __init__(self, root):
        self._root = root

    def public_read(self, key, if_none_match=None):
        """Model GET and conditional GET from the origin, without a network."""
        try:
            if key != LATEST and not is_fixed_key(key):
                raise FileNotFoundError
            content = (self._root / key).read_bytes()
        except FileNotFoundError:
            return 404, {"Cache-Control": response_cache_control(key, 404)}, b""
        etag = f'"{hashlib.sha256(content).hexdigest()}"'
        status = 304 if if_none_match == etag else 200
        return status, {"Cache-Control": response_cache_control(key, status), "ETag": etag}, (
            content if status == 200 else b""
        )

    def put_fixed(self, key, source):
        if not is_fixed_key(key):
            raise MirrorError("target gate: uploader can only create allowlisted fixed keys")
        path = self._root / key
        with temporary_sibling(path) as pending:
            with source.open("rb") as stream:
                shutil.copyfileobj(stream, pending)
            pending.close()
            try:
                os.link(pending.name, path)
            except FileExistsError:
                if fingerprint(path) != fingerprint(source):
                    raise MirrorError(f"origin upload: immutable object conflict at {path.name}") from None

    def fingerprint(self, key):
        if not is_fixed_key(key):
            raise MirrorError("target gate: use the pointer writer to read latest")
        try:
            return fingerprint(self._root / key)
        except FileNotFoundError:
            return None

    @contextmanager
    def pointer_writer(self):
        self._root.mkdir(parents=True, exist_ok=True)
        with (self._root / ".latest.lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise MirrorError("target gate: exclusive pointer writer unavailable; rerun") from None
            writer = LocalPointerWriter(self._root / LATEST)
            try:
                yield writer
            finally:
                writer._active = False
