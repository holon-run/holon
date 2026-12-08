"""Resolve the exact upstream GitHub Release; never resolve GitHub's latest."""

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from .sync import (
    SHA256, TAG, MirrorError, assets_for, fingerprint, publish, utc_timestamp,
)


REPOSITORY = "holon-run/holon"
RELEASE_WORKFLOW = ".github/workflows/release.yml"
PUBLISH_JOB = "Publish GitHub release"


def positive_int(value):
    return type(value) is int and value > 0


def commit_sha(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None


class GitHub:
    def request(self, route, *flags, destination=None):
        try:
            result = subprocess.run(
                ["gh", "api", "--hostname", "github.com", f"repos/{REPOSITORY}/{route}", *flags],
                stdin=subprocess.DEVNULL,
                stdout=destination if destination is not None else subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                check=True,
                timeout=300,
            )
            if destination is None:
                return json.loads(result.stdout)
        except (OSError, ValueError, subprocess.SubprocessError):
            # gh may report upstream text or a signed redirect URL. Never replay it.
            raise MirrorError("GitHub source: request failed; check the upstream release and retry") from None

    def tag_commit(self, tag):
        obj = self.request(f"git/ref/tags/{tag}")["object"]
        for _ in range(8):
            if not commit_sha(obj["sha"]):
                break
            if obj["type"] == "commit":
                return obj["sha"]
            if obj["type"] != "tag":
                break
            obj = self.request(f"git/tags/{obj['sha']}")["object"]
        raise MirrorError("release selection: tag does not resolve to a commit")

    def publication_window(self, event_run):
        run_id = event_run["id"]
        attempt = event_run["run_attempt"]
        if not positive_int(run_id) or not positive_int(attempt):
            raise MirrorError("release selection: invalid run ID or attempt")
        route = f"actions/runs/{run_id}/attempts/{attempt}"
        run = self.request(route)
        if (
            run["id"] != run_id
            or run["run_attempt"] != attempt
            or run["status"] != "completed"
            or run["conclusion"] != "success"
            or run["path"] != RELEASE_WORKFLOW
            or run["event"] not in ("push", "workflow_dispatch")
            or run["repository"]["full_name"] != REPOSITORY
            or run["head_repository"]["full_name"] != REPOSITORY
            or run["head_branch"] != event_run["head_branch"]
            or run["head_sha"] != event_run["head_sha"]
            or not commit_sha(run["head_sha"])
        ):
            raise MirrorError("release selection: run/attempt is not the successful upstream Release")
        pages = self.request(f"{route}/jobs", "--paginate", "--slurp")
        jobs = [job for page in pages for job in page["jobs"] if job["name"] == PUBLISH_JOB]
        if len(jobs) != 1 or jobs[0]["conclusion"] != "success":
            raise MirrorError("release selection: no unique successful publish job in this attempt")
        steps = [step for step in jobs[0]["steps"] if step["name"] == PUBLISH_JOB]
        if len(steps) != 1 or steps[0]["conclusion"] != "success":
            raise MirrorError("release selection: no unique successful stable publish step")
        return utc_timestamp(steps[0]["started_at"]), utc_timestamp(steps[0]["completed_at"])

    def release(self, tag):
        return self.request(f"releases/tags/{tag}")

    def download(self, asset_id, path):
        with path.open("wb") as stream:
            self.request(
                f"releases/assets/{asset_id}", "--header", "Accept: application/octet-stream",
                destination=stream,
            )


def release_assets(tag, release):
    expected = {asset.name for asset in assets_for(tag)}
    assets = {}
    ids = set()
    for asset in release["assets"]:
        name = asset["name"]
        if name not in expected:
            continue
        asset_id, size, digest = asset["id"], asset["size"], asset["digest"]
        if (
            name in assets or asset_id in ids or not positive_int(asset_id)
            or not positive_int(size) or asset["state"] != "uploaded"
            or not isinstance(digest, str) or not digest.startswith("sha256:")
            or not SHA256.fullmatch(digest.removeprefix("sha256:"))
        ):
            raise MirrorError(f"GitHub source: invalid Release asset metadata for {name}")
        assets[name] = (asset_id, size, digest.removeprefix("sha256:"))
        ids.add(asset_id)
    if assets.keys() != expected:
        raise MirrorError("GitHub source: missing required Release assets")
    return assets


def sync_release(event_name, ref, event, target, github, open_target):
    if not target:
        return None, "skipped: no mirror target configured"
    if ref != "refs/heads/main" or event["repository"]["full_name"] != REPOSITORY:
        raise MirrorError("entry gate: mirror must run on main in the upstream repository")
    if event_name == "workflow_run":
        upstream = event["workflow_run"]
        if event["action"] != "completed" or upstream["conclusion"] != "success":
            return None, "skipped: upstream Release did not succeed"
        tag = upstream["head_branch"]
    elif event_name == "workflow_dispatch":
        upstream = None
        tag = event["inputs"]["tag"]
    else:
        raise MirrorError("entry gate: unsupported event")

    if not isinstance(tag, str) or not TAG.fullmatch(tag):
        if upstream is not None:
            return None, "skipped: not a stable tag"
        raise MirrorError("release selection: dispatch requires a stable vX.Y.Z tag")

    commit = github.tag_commit(tag)
    if upstream is not None:
        start, end = github.publication_window(upstream)
        if commit != upstream["head_sha"]:
            raise MirrorError("release selection: stable tag commit does not match the upstream run")
    release = github.release(tag)
    if release["tag_name"] != tag:
        raise MirrorError("release selection: upstream Release tag mismatch")
    if release["draft"] is not False or release["prerelease"] is not False:
        return tag, "skipped: Release is not public and stable"
    published_at = release["published_at"]
    published = utc_timestamp(published_at)
    if upstream is not None and not start <= published <= end:
        raise MirrorError("release selection: publication is outside the upstream publish step; dispatch the stable tag")
    assets = release_assets(tag, release)

    # The target name isn't an authority. This must fail before downloading any
    # assets when a trusted target adapter is unavailable.
    with open_target(target) as origin, tempfile.TemporaryDirectory() as staged:
        directory = Path(staged)
        for name, (asset_id, size, sha) in assets.items():
            path = directory / name
            github.download(asset_id, path)
            if fingerprint(path) != (size, sha):
                raise MirrorError(f"GitHub source: downloaded bytes do not match Release metadata for {name}")
        current = github.release(tag)
        if (
            any(current[field] != release[field] for field in (
                "id", "tag_name", "published_at", "draft", "prerelease"
            ))
            or release_assets(tag, current) != assets
            or github.tag_commit(tag) != commit
        ):
            raise MirrorError("GitHub source: Release or tag changed during staging; rerun")
        return tag, publish(tag, published_at, directory, origin)


def open_target(target):
    from .oidc import PRODUCTION, REHEARSAL
    from .oss import open_oss

    if target not in {PRODUCTION, REHEARSAL}:
        raise MirrorError("target gate: no approved mirror adapter; no credentials or writes attempted")
    return open_oss(target)


def main():
    target = os.environ.get("HOLON_RELEASE_MIRROR_TARGET")
    claims_only = os.environ.get("HOLON_RELEASE_MIRROR_CLAIMS_ONLY", "0")
    if claims_only != "0":
        from .oidc import collect_rehearsal_claims

        # Return from the process entrypoint before resolving a release or opening OSS.
        if claims_only != "1":
            print("OIDC: invalid claims-only mode", file=sys.stderr)
            return 1
        try:
            claims = collect_rehearsal_claims(os.environ, target)
        except MirrorError as error:
            print(error, file=sys.stderr)
            return 1
        print(json.dumps(claims))
        return 0

    event_name = os.environ.get("GITHUB_EVENT_NAME")
    tag = None
    status = 0
    try:
        if target:
            event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
            hint = (
                event.get("workflow_run", {}).get("head_branch")
                if event_name == "workflow_run"
                else event.get("inputs", {}).get("tag")
            )
            if isinstance(hint, str) and TAG.fullmatch(hint):
                tag = hint
            tag, detail = sync_release(
                event_name, os.environ.get("GITHUB_REF"), event, target, GitHub(), open_target,
            )
        else:
            detail = "skipped: no mirror target configured"
    except MirrorError as error:
        status, detail = 1, str(error)
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        status, detail = 1, "invalid upstream metadata or local I/O error; inspect the run and retry"

    line = f"Release mirror ({tag or 'no stable tag'}): {detail}"
    if status:
        line += ". Resolve the error before rerunning; do not reset or bypass the origin lock."
    print(line)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a", encoding="utf-8") as file:
            file.write(f"{line}\n")
    return status


if __name__ == "__main__":
    raise SystemExit(main())
