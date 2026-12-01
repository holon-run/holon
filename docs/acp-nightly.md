# agy ACP nightly

The [independent workflow](../.github/workflows/acp-nightly.yml) schedules
the existing `real_agy_acp_smoke` on `holon-run/holon` `main` at 18:37 UTC
on GitHub-hosted Ubuntu x86-64. It is not a PR, release, or required check.
Only attempt 1 of a scheduled run can enter the credential job. A manual
dispatch on `main` is a deliberately red, credential-free diagnostic.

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
fixed local fixtures. It checks the missing-key skip, rejection of a
broader-scope credential, denied manual, rerun, non-main and fork paths,
valid and tampered digests, authentication failure, missing/duplicate/zero-test
reports, and summary redaction. It does not need a GitHub runner, agy,
Cargo, credentials, or network access.
