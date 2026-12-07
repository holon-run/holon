# Measuring v130 startup time

This is a manual study for #4954, not a CI benchmark. Use disposable
synthetic homes only. It does not measure a real 96 GB home, improve the
backfill algorithm, or change the backup, migration, or readiness contract.

## Build three comparable binaries

From a clean checkout containing this directory, set `candidate` to the
commit to study (`HEAD` for a new comparison). The timing-only commit is
the first measurement commit: it adds phase and backup timers but no
heartbeat or counters. The unmodified base checks whether those timers
distort v130 or total offline time. Use the measurement PR branch if the
timing-only commit is not in your checkout's history.

```bash
set -euo pipefail
raw=3e80e66b4164099b9a4090a7774cd4b5b4506c27
timed=b5b70f7ac0b3380394e935c7d26d5247085bd1a6
candidate=$(git rev-parse HEAD)
study=$(mktemp -d "${TMPDIR:-/tmp}/holon-v130-study.XXXXXX")
mkdir "$study/bin" "$study/fixtures" "$study/round-tmp"
git worktree add --detach "$study/build" "$raw"
(
  cd "$study/build"
  export CARGO_BUILD_JOBS=4 CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_LTO=off
  export CARGO_TARGET_DIR="$study/build-target"
  unset HOLON_PKG_VERSION_OVERRIDE
  for sha in "$raw" "$timed" "$candidate"; do
    git switch --detach "$sha"
    test -z "$(git status --porcelain)"
    cargo build --locked --release --bin holon
    install -m 755 "$CARGO_TARGET_DIR/release/holon" "$study/bin/$sha"
    "$study/bin/$sha" --version
  done
)
git worktree remove "$study/build"
```

Use the same toolchain, flags, and machine for all builds. Keep the three
binaries or record their SHA-256 receipts before removing them. The binary
version embeds a short Git SHA; the manifest below records the full SHA
in the filename and checks both the embedded value and the file SHA-256.

## Generate and compare

Run in the same shell from the checkout above, with Python 3 and SQLite
support for `STRICT` tables. Allow room for the four immutable fixtures as
well as a private working copy, its verified SQLite backup, journals, and
logs. Use a short temporary root (UNIX socket paths have a length limit)
on a disk with ample free space; `/tmp` may be RAM-backed.

```bash
for rows in 10000 1000000; do
  for distribution in balanced concentrated; do
    python3 -B benchmark/v130/generate.py --seed 4954 \
      --output-dir "$study/fixtures/$rows-$distribution" \
      --rows "$rows" --distribution "$distribution"
  done
done

python3 - "$study" "$raw" "$timed" "$candidate" <<'PY'
import hashlib, json, pathlib, subprocess, sys

root = pathlib.Path(sys.argv[1])
versions = []
for label, commit in zip(("raw", "timing", "candidate"), sys.argv[2:]):
    rel = pathlib.Path("bin") / commit
    with (root / rel).open("rb") as binary:
        sha = hashlib.sha256()
        for chunk in iter(lambda: binary.read(1 << 20), b""):
            sha.update(chunk)
    short_commit = subprocess.check_output(
        ["git", "rev-parse", "--short", commit], text=True,
    ).strip()
    versions.append(dict(label=label, bin=str(rel),
                         expect_sha256=sha.hexdigest(), expect_git_sha=short_commit))
tiers = [
    dict(name=f"{rows}-{dist}", fixture=f"fixtures/{rows}-{dist}")
    for rows in (10_000, 1_000_000) for dist in ("balanced", "concentrated")
]
(root / "manifest.json").write_text(json.dumps(dict(
    schema=1, versions=versions, tiers=tiers, rounds=3, probe_interval_s=0.1,
), indent=2))
PY

# Linux example with bubblewrap; mount only synthetic inputs and system tools.
bwrap --unshare-net --unshare-pid --die-with-parent --clearenv \
  --setenv PATH /usr/bin:/bin --setenv HOME /tmp/empty-home \
  --ro-bind /usr /usr --ro-bind /bin /bin --ro-bind /sbin /sbin \
  --ro-bind /lib /lib --ro-bind /lib64 /lib64 \
  --proc /proc --dev /dev --tmpfs /tmp \
  --bind "$study" /study --ro-bind "$PWD/benchmark/v130" /tools \
  --chdir /study python3 -Bu /tools/compare.py --manifest /study/manifest.json \
  --out /study/results --tmp-root /study/round-tmp \
  --per-round-timeout-s 600 --max-total-time-s 7200 --min-free-mb 8192
```

Use an idle machine, do not flush global page caches, and do not compile
during the comparison. Every round copies the same fixture without reusing
a migrated home; report this as a copy-warmed workload, not a cold-cache
measurement. The runner interleaves versions. It supplies private
`HOME`, `HOLON_HOME`, workspace and socket paths and a minimal environment.
It binds and probes only loopback. The model endpoint is a closed loopback
address, with a fixed non-secret placeholder used to satisfy startup
configuration; no provider call or account is required. The sandbox
above leaves host homes, credentials, and external routes unavailable.

The runner budgets each round's temporary growth at the greater of
512 MiB and six times the source DB size, in addition to the configured
free-space reserve. It samples free space on the working filesystem:
concurrent writers can consume that budget, and it is not an OS quota.
The round deadline covers copy, startup and polling; the study deadline
covers the scheduled rounds after validating inputs. Budget aborts and
invalid rounds are not successes. A lower bound is reported only if the
corresponding start boundary was seen. Retain the incomplete result if
you repeat it with a different budget.

## Read the result

Open `results/report.md` for the summary, `results/results.json` for the
environment, binary and fixture receipts, per-round values and aggregates,
and `results/rounds/` for the raw logs. For example:

```bash
python3 -m json.tool "$study/results/results.json" | less
```

The offline interval begins at `starting pre-server runtime preparation`
and ends when the same loopback `GET /health` probe on each binary observes
HTTP 200 and `startup.phase == "ready"`. A bound listener or a `starting`
response is not enough. This interval includes later migrations and daemon
preparation, not just v130; the endpoint includes probe latency. The raw
binary has no backup split or per-phase times: these are missing, not zero.
Compare backup generation (including fsync), validation and total, plus v130
phases, v130 through commit, and total offline separately. Report
within-version spread before interpreting differences.

The fixture exercises five evidence families, legacy seed candidates,
same-name older incarnations and tombstone/current rows. It deliberately
does not populate interrupted execution attempts, outcomes, or work
executions. A near-zero recovery-outcome phase on this fixture therefore
does not bound that phase's cost on other databases. Evidence of a hot
phase is not evidence that a specific query or content check dominates it.
