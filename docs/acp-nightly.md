# agy ACP nightly

The [independent workflow](../.github/workflows/acp-nightly.yml) schedules
the existing `real_agy_acp_smoke` on `holon-run/holon` `main` at 18:37 UTC
on GitHub-hosted Ubuntu x86-64. It is not a PR, release, or required check.
Only attempt 1 of a scheduled run can enter the credential job. A manual
dispatch on `main` is a deliberately red, credential-free diagnostic.

## Maintainer setup

Before enabling the live probe, set up the GitHub Environment `acp-nightly`
with a deployment branch rule allowing **only `main`**. Do not rely on
GitHub automatically creating an Environment: that creates an empty one
without branch protection. Put `ACP_NIGHTLY_GEMINI_API_KEY` **only** in this
Environment; do not define that name at repository or organization scope.
GitHub combines secret scopes in the workflow context.

Confirm non-production project quotas and agree on a stop condition before
adding the key. To stop the live probe, remove the Environment secret; to stop
all scheduling, disable the workflow. One scheduled probe and at most two
ACP prompts are not a hard budget or upstream request limit.

An empty or absent key reports `SKIPPED_NO_CREDENTIAL` without downloading
agy, setting up Rust, compiling, or calling a model. No other key, ADC,
login state, or runner home is passed to the probe. For a live attempt, the
workflow checks the locked SHA-512 before extracting the package and verifies
the exact agy version. The clean home and root-owned installation, launched
without privilege escalation, backstop the wrapper's disabled auto-updater.
An upstream manifest change is informational, not an automatic pin change.

Only the allowlisted summary is published; no raw output or artifacts are
uploaded. A `PASS` requires one test, the locked version, resume verification,
and successful cleanup. Do not count skips or redacted fixture results as
live acceptance; retain the link to the first successful scheduled Actions
run on `main` with `resume_ok=true` and `cleanup_ok=true`.

## Offline acceptance

From the repository root, using Python 3.9 or later:

```sh
python3 -B tests/acp_nightly_offline.py
```

The command uses the workflow's gate, digest check, and summary code against
fixed local fixtures. It checks the missing-key skip, denied manual, rerun,
non-main and fork paths, valid and tampered digests, authentication failure,
missing/duplicate/zero-test reports, and summary redaction. It does not need
a GitHub runner, agy, Cargo, credentials, or network access.
