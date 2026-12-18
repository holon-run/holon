# agy ACP nightly

**Scheduling is disabled (issue #5555).** The
[independent workflow](../.github/workflows/acp-nightly.yml) has no
`schedule` trigger any more. Each night it spent about 13 minutes on
preparation and online API quota, `agy` stayed locked at 1.5.21, and the
`authentication` failures of #4891 and #5066 came from the `holon-acp` client
skipping the ACP `authenticate` step (fixed in issue #5555), not from the
nightly credential. The existing `real_agy_acp_smoke` is a local or on-demand
run instead: run it by hand when upgrading `agy` or changing ACP code, following
[the manual smoke test](local-operator-troubleshooting.md#manual-real-model-smoke-test).

The workflow keeps `workflow_dispatch` and is not a PR, release, or required
check. Its tooling still admits only attempt 1 of a scheduled run on `main`
to the credential job, so a manual dispatch on `main` is a deliberately red,
credential-free diagnostic that exercises the offline checksum-rejection path
and never calls a model. The sections below describe that retained tooling
for whoever re-enables a schedule.

## Maintainer setup

Before merging, the operator must confirm the **`main`-only** deployment
branch policy for the GitHub Environment `acp-nightly`. Before enabling the
live probe, create that Environment, apply the rule, and put
`ACP_NIGHTLY_GEMINI_API_KEY` **only** in that Environment. Do not define that
name at repository or organization scope. GitHub combines these scopes in
the `secrets` context: if the Environment secret is absent, a same-named
repository or organization secret would silently take its place. The
initial job has no Environment and checks only a boolean; if it sees a
same-named secret there, it stops with `credential_scope` and never starts
the probe job.

Do not rely on GitHub automatically creating an Environment: that creates
an empty one without deployment protection. If this happens on the first
scheduled run, there is no key to inject: a broader-scope key is refused
before the probe job, and an empty Environment yields `SKIPPED_NO_CREDENTIAL`.

Confirm non-production project quotas and agree on a stop condition before
adding the key. To stop the live probe, remove the Environment secret; to stop
all scheduling, disable the workflow. One scheduled probe and at most two
ACP prompts are not a hard budget or upstream request limit.

An empty or absent key reports `SKIPPED_NO_CREDENTIAL` without downloading
agy, setting up Rust, compiling, or calling a model. No other key, ADC,
login state, or runner home is passed to the probe. For a live attempt, the
workflow checks the locked SHA-512 before extracting the package and verifies
the exact agy version and update isolation before the only step that receives
the key. The clean home and root-owned installation, launched without
privilege escalation, backstop the wrapper's disabled auto-updater. The
probe job independently rejects partial reruns, which can reuse prior gate
outputs. An upstream manifest change is informational, not an automatic pin
change.

Only the allowlisted result and numeric build progress are logged; no raw
child output or artifacts are uploaded. A `PASS` requires one test, the
locked version, resume verification, and successful cleanup. Do not count
skips or redacted fixture results as live acceptance; retain the link to the
first successful scheduled Actions run on `main` with `resume_ok=true` and
`cleanup_ok=true`.

## Identifying the last reported prepare step

The probe job shows four prepare steps: download and checksum, isolated
install and version check, Rust toolchain, then build and exact discovery.
They run on one runner with one 45-minute prepare deadline. Each privileged
install command has at most 30 seconds; the build has at most 2,400 seconds.
The build logs start, end, and at most one heartbeat every 60 seconds,
even when Cargo is silent. An unchanged artifact count is not evidence of
forward progress. Only successful exact discovery permits the smoke step.

## Dependency cache

Between the toolchain and the build, the job restores one exact-key cache of
third-party Rust dependencies (`acp-nightly-rust-deps-v1-<host>-rustc<version>
-lock<hash>-...`), keyed by host, rustc version, `Cargo.lock`, and the Cargo
profile environment. There are no fallback keys. The build step verifies the
restored file list against a saved manifest; a miss, an unavailable cache
service, or an incomplete restore is discarded and the build runs cold. The
locked build and exact discovery always run, hit or miss.

The cache is saved only after both succeed and before the credential is
injected, so an authentication failure still prewarms the next run. Local
crates and the discovered test binary are removed first; the smoke runs a
copy kept in the prepare directory. A restore or save failure is reported on
its own step and never becomes a verdict. `acp-nightly cache ...` log lines
record the key, hit, file count, bytes, and timing.

If logs or artifacts are unavailable, inspect the Jobs API for the **specific
attempt** (use the run ID and attempt number from Actions):

```sh
gh api --paginate --slurp \
  "repos/holon-run/holon/actions/runs/${RUN_ID}/attempts/${ATTEMPT}/jobs" \
  | python3 -B scripts/acp_nightly.py prepare-evidence
```

The command reports the last started prepare step recorded by GitHub and
its reported status. `in_progress` is not completion; `unknown` means no
prepare step was reported. Neither result identifies the runner's failure
cause or supplies a final smoke verdict. Do not retry to replace a missing
natural sample.

## Offline acceptance

From the repository root, using Python 3.9 or later:

```sh
python3 -B tests/acp_nightly_offline.py
```

The command uses the workflow's gate, digest check, and summary code against
fixed local fixtures. It checks the missing-key skip, rejection of a
broader-scope credential, denied manual, rerun, non-main and fork paths,
valid and tampered digests, authentication failure, missing/duplicate/zero-test
reports, and summary redaction. It also checks each install timeout, the
shared deadline, exact test discovery, safe heartbeat output, the workflow
credential boundary, and last-step evidence from synthetic Jobs API pages.
It does not need a GitHub runner, agy, Cargo, credentials, or network access.
