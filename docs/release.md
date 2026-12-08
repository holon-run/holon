# Release

Holon releases are published from version tags.

## macOS menu app

The macOS release also builds `Holon.app` for macOS 13 or later. The app is a
native SwiftUI menu bar control plane and bundles the matching Rust runtime at
`Contents/Resources/bin/holon`.
The DMG is a universal (x86_64 + arm64) artifact, so one download supports
Apple Silicon and Intel Macs.
The DMG volume opens with `Holon.app` beside an `/Applications` symlink and a
baked-in Finder layout, so installing is the usual drag-to-Applications step;
`scripts/create-macos-dmg.sh` builds and verifies that layout.

Local packaging:

```bash
make macos-menu-package
```

The `macos-app` job in the nightly/manual full CI sweep builds and tests the
app and produces an unsigned DMG. Run `make macos-menu-test` locally when
changing the menu app; pull requests do not run the macOS packaging job.

The script always verifies the bundle and emits `Holon-<version>.dmg` plus a
SHA-256 file. Local notarization may use `MACOS_NOTARY_PROFILE`. GitHub Actions
imports the Developer ID certificate and uses Apple ID notarization with:

- `MACOS_DEVELOPER_ID_APPLICATION`
- `MACOS_CERTIFICATE_P12` and `MACOS_CERTIFICATE_PASSWORD`
- `MACOS_NOTARY_APPLE_ID`, `MACOS_NOTARY_PASSWORD`, and
  `MACOS_NOTARY_TEAM_ID`
- `HOLON_SPARKLE_PUBLIC_KEY`
- `HOLON_SPARKLE_PRIVATE_KEY`, used only to sign update archives and appcast
  entries

These values are required for production tag releases. Official bundles use the
repository's GitHub Releases stable `releases/latest/download/appcast.xml`
asset, not a separate host. Beta tags do not publish a menu app or appcast.
Local packages without Sparkle configuration do not check for updates; to test
a separate signed feed, set both `HOLON_SPARKLE_FEED_URL` and
`HOLON_SPARKLE_PUBLIC_KEY`. Keep the production Sparkle key stable across
releases; already-installed copies use their embedded key to verify updates.

The tag-based `Release` workflow already includes the macOS app job. It imports
the certificate into a temporary keychain, signs the app and bundled runtime,
notarizes both the app archive and DMG, staples the notarization ticket,
generates an appcast with the signed DMG enclosure, and refuses to publish if
that entry is missing its Sparkle signature. The
certificate secret must contain the base64-encoded `.p12` export; no signing
secret is needed for pull requests.

After publishing a stable release that contains the startup fix, verify in a
separate macOS user account that its GitHub appcast resolves to that release.
When another stable release is available, launch the previous fixed build
without using **Check for Updates…**, confirm that Sparkle offers the newer
build, and install and relaunch it. Sparkle schedules checks and respects
user preferences; automatic checking does not imply silent installation.
For older copies that never started their updater, use **Check for Updates…**
if they were installed from the official DMG, or replace a package with missing
Sparkle configuration by installing an official DMG.

Every release tag is blocked until the **Release E2E** workflow has passed for
the exact tag commit and intended release tag. That workflow builds one
candidate image, records its immutable digest, runs the production image smoke
test, executes the real-LLM core suite against that exact digest, and uploads a
machine-readable attestation. The default model route is
`dashscope-token-plan/qwen-3.7`.

## Versioning

Keep `Cargo.toml` aligned with the tag. For example, `v0.13.0` must be released
from a commit whose crate version is `0.13.0`.

## Release notes

The published GitHub Release body is the heredoc embedded in the
"Prepare release notes" step of `.github/workflows/release.yml`. The release
workflow publishes that text verbatim; nothing else generates or refreshes it.

Rewrite the notes for **every** release as part of the release-prep commit,
before pushing the tag:

- replace the overview and `## Changes` sections with this version's actual
  changes, grouped by theme, with each item linking the feature or fix PR
  (or the commit, for direct pushes) rather than only the release-prep PR
- confirm the asset-support paragraph matches the artifacts this release
  actually ships, and keep the `## Install` section's `${GITHUB_REF_NAME}`
  placeholders
- after the release workflow publishes, open the GitHub Release page and
  verify the body describes this version, not the previous one

v0.47.0 and v0.48.0 were published with the frozen v0.46.0 notes because
their pre-release commits skipped this rewrite; their pages were repaired
afterwards with `gh release edit <tag> --notes-file <body.md>`. Merging the
release branch back into `main` after tagging also keeps the baseline notes
on `main` current for the next release.

## Publish

Before creating the tag:

1. Run the `Release E2E` workflow with the candidate commit, intended tag, and
   exactly one previous-release source:
   - `previous_image`: a full, resolvable container image reference; or
   - `previous_ref`: a release tag such as `v0.31.1`, used to build an image
     from that release's verified Linux binary asset.
   The workflow fails rather than falling back when an explicit image is
   invalid, when both inputs are set, or when neither input is set.
2. Confirm the uploaded `summary.json`, JUnit report, and secret scan all pass.
3. Record the successful workflow run and candidate digest in the release
   preparation notes.

```bash
git tag v0.13.0
git push origin v0.13.0
```

When the tag is pushed, the release workflow first verifies the uploaded E2E
attestation. The attestation must match:

- the tag commit SHA
- the release tag
- a successful `Release E2E` workflow run
- an immutable candidate image digest

A stable tag may instead promote the beta attestation for a beta tag that
points at the identical commit and shares the stable version base
(`v0.62.0` promoting `v0.62.0-beta.*`). The beta tag keeps its own prerelease
history; the stable tag remains a separate tag on the same commit.

No GitHub Release, Homebrew formula, or public container tag is published before
that check passes.

The release workflow builds and uploads:

- `holon-linux-amd64.tar.gz`
- `holon-darwin-amd64.tar.gz`
- `holon-darwin-arm64.tar.gz`
- `Holon-<version>.dmg` (universal macOS app) with its SHA-256 file and the
  signed Sparkle `appcast.xml`
- `checksums.txt`

After the GitHub release is published successfully, the workflow publishes the
public Linux amd64 container tags:

- `ghcr.io/holon-run/holon:<version>`
- `ghcr.io/holon-run/holon:latest`

A beta tag promotes the already verified candidate image digest. A stable tag
that promotes a beta attestation cannot reuse the candidate image unchanged:
the candidate binary bakes the beta tag into `holon --version`. The workflow
rebuilds the identical commit with the stable version identity, runs the
container smoke check, and only then pushes the stable container tags.

The image runs `holon serve --listen 0.0.0.0:7878` in the foreground. A
non-loopback listener requires `HOLON_CONTROL_TOKEN`, so container deployments
must provide one. The service also validates its configured model provider at
startup, so deployments must provide `HOLON_MODEL` and the corresponding
provider credentials.

The workflow also generates `Formula/holon.rb`. If `HOMEBREW_TAP_TOKEN` is
configured, it pushes the formula to `holon-run/homebrew-tap`; otherwise the
formula is available as a workflow artifact.

### npm platform packages

Stable tags also publish the npm distribution channel. The `npm` job in the
release workflow runs as a sibling of the GitHub Release job (it only needs
the built release artifacts and the E2E gate), so an npm failure never
blocks the GitHub Release, Homebrew, or DMG chain, and beta tags never
publish npm.

The channel is a meta package plus platform binary packages, with no
install-time scripts and no downloads:

- `@holon-run/holon` — the package users install; `bin/holon.js` resolves
  the platform package for `process.platform`/`process.arch` and passes
  argv, stdio, exit codes, and signals through to the real binary.
- `@holon-run/holon-darwin-arm64`, `@holon-run/holon-darwin-x64`, and
  `@holon-run/holon-linux-x64-gnu` — platform packages materialized in CI
  from the release tarball contents (`bin/holon` plus the bundled
  `agent_templates/github-solver`), so npm installs receive exactly the
  release-verified bytes.

Package versions are stamped from the tag by
`packages/npm/scripts/stamp-version.mjs` after the workflow validates the
tag matches `Cargo.toml`, so npm package versions always equal the runtime
version and never require per-release manual bumps.
`packages/npm/scripts/verify-packages.mjs` then fails closed unless the
package set, scope, optionalDependencies pins, and tarball shapes match the
allowlist (the meta package stays under 1MB with no binaries).

Publishing uses npm trusted publishing (GitHub Actions OIDC, `id-token:
write`) with `--provenance` and `--access public`; no npm tokens are stored
in repository secrets. The job verifies the published version, the `latest`
dist-tag, and visible provenance attestations afterwards, and skips
packages already on the registry so re-running a tag stays idempotent.

First-time setup is done (2026-11-30): the four package names exist on the
registry with `0.0.0` placeholders, and each carries a trusted publisher
pointing at `holon-run/holon` with workflow `release.yml` and no
environment. npm only attaches a trusted publisher to a package that
already exists, so a package that is ever removed must be re-bootstrapped
the same way: publish a placeholder first, then `npm trust github <pkg>
--file release.yml --repository holon-run/holon --allow-publish`. The
placeholders sit on the `latest` dist-tag until the first stable tag
publishes real versions; the meta placeholder fails closed with install
guidance instead of silently installing nothing.

## Stable release mirror contract

The separate `Stable Release Mirror` workflow listens for a successful
`Release` run. It verifies the upstream run and attempt, the stable tag's
commit, and the publication time from the successful publish step. It never
looks up GitHub's latest release. To retry or backfill after a mirror target
is available, dispatch `Stable Release Mirror` on `main` with the exact
published `vX.Y.Z` tag. Use manual dispatch if an upstream re-run did not
republish the Release or if automatic runs were superseded while queued.

No job starts when the repository variable `HOLON_RELEASE_MIRROR_TARGET` is
unset. `aliyun-oss-rehearsal` and `aliyun-oss` are the only recognized names.
An unknown name fails without requesting OIDC or downloading assets. A valid
target does not change the upstream Release. The selected target and trigger
together resolve to one of three pre-created GitHub environments; see the
mapping table under OIDC identity and staged enablement. Leave the target
unset until the rehearsal prerequisites below are ready. For the production
target `aliyun-oss`: **Do not set it yet.** The production prerequisites
below also apply to the first manual production run.

All keys below are relative to the mirror base (which may include a prefix).
There is no root-level `latest.json` or alternate pointer.

| Key | JSON or content | Successful response `Cache-Control` |
| --- | --- | --- |
| `releases/latest.json` | `{schema_version: 1, tag, manifest_sha256}`; the SHA-256 covers the exact manifest bytes | `public, no-cache, max-age=0, must-revalidate` |
| `releases/download/<tag>/manifest.json` | `{schema_version: 1, tag, published_at, assets}` | `public, max-age=31536000, immutable` |
| `releases/download/<tag>/<name>` | Unchanged upstream asset bytes | `public, max-age=31536000, immutable` |

Never serve a stale pointer without origin revalidation. All 404 responses
use `no-store`, even under a versioned path. Before enabling a CDN, verify
that a missing object becomes visible immediately after upload, and that
the next pointer request revalidates after an update.

`published_at` is the upstream UTC RFC 3339 publication time. `assets` is
sorted by unique basename. Each entry has `name`, `kind`, `platform`, `arch`,
`size` in bytes, and lowercase hexadecimal `sha256` of the original bytes.
The schema-version-1 allowlist and enum combinations are:

| Asset name | `kind` | `platform` | `arch` |
| --- | --- | --- | --- |
| `holon-linux-amd64.tar.gz` | `cli` | `linux` | `amd64` |
| `holon-darwin-amd64.tar.gz` | `cli` | `macos` | `amd64` |
| `holon-darwin-arm64.tar.gz` | `cli` | `macos` | `arm64` |
| `Holon-<X.Y.Z>.dmg` | `dmg` | `macos` | `universal` |
| `holon-android-<tag>.apk` | `apk` | `android` | `any` |
| `install.sh` | `installer` | `any` | `any` |
| `checksums.txt`, `install.sh.sha256` | `checksum` | `any` | `any` |
| `Holon-<X.Y.Z>.dmg.sha256` | `checksum` | `macos` | `universal` |
| `holon-android-<tag>.sha256` | `checksum` | `android` | `any` |

`any` means the file is not selected by that field; `universal` denotes
the combined macOS amd64/arm64 artifact. Never mirror `appcast.xml`, AABs,
or upstream JSON. Some checksum files also list excluded assets; the sync
verifies only the entries for allowlisted payloads and copies the checksum
files without rewriting them.

The sync verifies staged bytes against GitHub asset digests and the upstream
checksum files. It creates fixed objects without replacing their contents,
verifies them from the origin, then creates and verifies the manifest. Only
then may the exclusive writer compare numeric versions and atomically replace
the origin pointer. Older versions only backfill; identical retries do not
replace the pointer. A failed pre-commit attempt leaves the previous pointer
intact, and a lost commit response requires an origin read-back, not a rollback.

### OSS publication lock

Use a private, never-versioned bucket. OSS ignores `x-oss-forbid-overwrite`
in buckets with versioning enabled **or suspended**. The sync holds the same
origin lock for fixed uploads and pointer updates. It checks for existing
objects, sends that header on every fixed PUT, and verifies actual bytes
from the origin with SHA-256 and length. A 409 is only idempotent when the
existing bytes match.

Before handing this prefix to any publisher, an administrator must create
`<prefix>/.holon-mirror/lease-v1` as a private, unsealed, Standard **Appendable**
object: append two bytes at position 0 once, then verify its type and even
length via origin HEAD. Omit `<prefix>/` when the prefix is empty. Exclude the
object from CDN access, sealing, lifecycle rules, replication, replacement, and
deletion. Give no other publisher write access to this prefix.

An even position `N` is free. The first one-byte `AppendObject(position=N)`
that OSS accepts advances the length to `N+1`; by OSS's single-object
atomicity and position check, no second append at `N` can succeed. Only the
request's own HTTP 200 with next-position `N+1` confers authority; a 409
can also contain `N+1` and never confers authority. The holder compares,
writes at most one candidate, and reads back the pointer directly from OSS
under that lock. Only after any write is known complete does it append at
its original odd position to release. This is not a bucket transaction or
a TTL lease. GitHub concurrency reduces contention but is not the lock.
Ordinary OSS `PutObject` is not conditional on the lock: this proof requires
that every principal with write access to the prefix uses this protocol,
including any maintenance or alternate CI entry point.

An odd or missing lock never triggers a takeover or bootstrap. If a pointer
PUT loses its receipt, the only success evidence is a byte-for-byte match
to the single strictly newer candidate on an origin GET. Otherwise the lock
stays held: a timeout is not proof the old request will not land later. Do
not retry that PUT, roll back, or unlock based on age. For recovery, disable
all publishing paths, contain old sessions, and prove that prior workers,
retries, and in-flight writes have drained. Inspect the pointer and all
referenced bytes. Only then may an authorized operator append one byte at
the current odd position and confirm the next even position. If the old
write cannot be ruled out, leave the lock held and escalate to storage
operations. Never reset, replace, delete, or recreate the lock to recover.

See OSS [AppendObject](https://www.alibabacloud.com/help/en/oss/developer-reference/appendobject),
[HeadObject](https://www.alibabacloud.com/help/en/oss/developer-reference/headobject),
and [PutObject](https://www.alibabacloud.com/help/en/oss/developer-reference/putobject).

### OIDC identity and staged enablement

1. Pre-create GitHub Environments `aliyun-oss-rehearsal`, `aliyun-oss` and
   `aliyun-oss-manual` **before the first run**: GitHub auto-creates a
   referenced environment with no protection. Restrict every environment's
   deployments to the protected `main` branch only, with no tag rule. The
   OIDC subject no longer carries `ref`, so these deployment branch rules
   are the required platform constraint, not defense in depth. Keep
   required reviewers off `aliyun-oss` — a pending approval would occupy the
   `stable-release-mirror` concurrency slot and silently delay every later
   automatic run — always on `aliyun-oss-manual`, and optional on
   `aliyun-oss-rehearsal`. Require branch reviews and CODEOWNERS review for
   workflow changes. The workflow never checks out the upstream run's SHA,
   and within this workflow only the protected mirror job can request OIDC.
   The trigger-to-environment mapping is closed; there is no third value:

   | Repository target | Trigger | Environment | Required reviewers |
   | --- | --- | --- | --- |
   | `aliyun-oss-rehearsal` | `workflow_run` or `workflow_dispatch` | `aliyun-oss-rehearsal` | Optional |
   | `aliyun-oss` | `workflow_run` (automatic) | `aliyun-oss` | None |
   | `aliyun-oss` | `workflow_dispatch` (manual) | `aliyun-oss-manual` | Always on |

2. Register the OIDC issuer `https://token.actions.githubusercontent.com`
   in RAM with the dedicated audience `holon-cn-release-mirror`. Use a
   dedicated rehearsal role with no production access. The production role
   is separate; leave it inactive pending step 5. The platform default
   `sub` is exactly
   `repo:holon-run/holon:environment:<environment-name>` with no `ref` or
   `workflow_ref` suffix. The rehearsal role matches only
   `environment:aliyun-oss-rehearsal`. In the production default-subject
   example below, the two distinct subjects are `environment:aliyun-oss`
   and `environment:aliyun-oss-manual`; do not combine them with rehearsal.
   [Alibaba Cloud RAM's OIDC role trust policy](https://www.alibabacloud.com/help/en/ram/user-guide/create-a-ram-role-for-a-trusted-idp)
   exposes only `oidc:iss`, `oidc:aud`, and `oidc:sub` as OIDC condition
   keys. Both `oidc:iss` and `oidc:aud` are required and accept only
   `StringEquals`. RAM has no separate workflow, ref, or environment
   condition keys, so the default environment subject cannot distinguish
   workflow files, even when GitHub deployment rules are pinned to `main`.
   The job-level `main` gate and in-process checks (including
   `workflow_ref`) are defense in depth: a mismatch stops the exchange
   without falling back to another audience, credential, or trust policy.
   To pin the called workflow in RAM, the
   [GitHub subject-template option](https://docs.github.com/en/actions/how-tos/secure-your-work/security-harden-deployments/oidc-with-reusable-workflows)
   would put `job_workflow_ref` into `sub` via the repository-wide
   `include_claim_keys` setting. That requires converting the mirror job
   to call a reusable workflow and changes the subject for every OIDC
   consumer in the repository, including npm trusted publishing and the
   Holonbot broker. This PR leaves the template and job shape unchanged;
   any migration requires a separate operator decision.
3. Configure the GitHub Environment named in step 1 using the following
   table. Both production environments use the `HOLON_OSS_` prefix;
   `aliyun-oss-rehearsal` uses `HOLON_OSS_REHEARSAL_`.

   | Suffix | GitHub Environment setting | Value |
   | --- | --- | --- |
   | `BUCKET` | Secret | Private OSS bucket; use a separate rehearsal destination |
   | `REGION` | Secret | OSS region for this destination |
   | `OIDC_PROVIDER_ARN` | Secret | OIDC provider ARN for this destination |
   | `ROLE_ARN` | Secret | RAM role ARN for this destination |
   | `PREFIX` | Variable | Optional path without leading/trailing slash; set only if safe to show in public logs. Omit for the existing default (bucket root). |
   | `OIDC_AUDIENCE` | Variable | Explicitly set the public, fixed audience `holon-cn-release-mirror`, identical to the provider and trust policy |
   | `PROTECTED_READY` | Variable | `1` only after the checks below |

   **Migration for an existing environment:** An authorized maintainer
   performs these steps during that environment's approved maintenance
   window, before the next mirror run:

   1. Keep the affected mirror path paused. Check names and presence only;
      do not share values. Do not define any of the four secret names at
      repository or organization scope: GitHub can use a same-name secret
      from one of those scopes if the Environment secret is absent. Treat
      any such definition as a blocker to resolve before proceeding.
   2. Add and verify the four same-name secrets in the specific GitHub
      Environment before the workflow switches to `secrets`. Confirm that
      the effective `PREFIX`, including the default if omitted, is safe to
      show in public logs before running the mirror. If not confirmed, keep
      that path paused.
   3. Once the workflow uses `secrets`, verify the four Environment secrets
      are present and remove the four obsolete Environment Variables in
      that same window before resuming the path. Do not preconfigure the
      automatic production path or reopen rehearsal for a manual production
      migration. Apply the checklist to other environments only when their
      own paths are separately authorized.

   A full mirror run fails before STS or OSS if a required input is missing,
   with no fallback to Environment Variables or long-lived keys. Rehearsal
   `claims_only` does not need the four destination secrets; it does not
   prove the destination is ready. This migration does not relax the exact
   workflow, ref, and environment trust requirements in step 5.
   Static and offline checks do not verify log redaction. On the next
   separately authorized run, verify the step environment, errors, and
   summary do not expose the four values. This change does not redact logs
   from earlier runs.

   Set `*_PROTECTED_READY=1` only after the three environments exist with
   their branch rules and the corresponding RAM role matches the verified
   subjects. Leave production readiness unset until step 5 is satisfied.
   GitHub repository variables `HOLON_RELEASE_MIRROR_TARGET` and
   `HOLON_RELEASE_MIRROR_AUTOMATIC` are separate: the job gate is evaluated
   before environment variables are available.
4. With `HOLON_RELEASE_MIRROR_AUTOMATIC` unset, select `aliyun-oss-rehearsal`
   and dispatch from `main` only after authorization. The PR supplies
   **simulated** offline evidence only. Before production enablement, an
   authorized repository or environment administrator collects real
   redacted claims in rehearsal using the release team's checklist and
   records them in #5006: `iss`, `aud`, `sub`, `ref`, `environment`,
   `workflow_ref`, `job_workflow_ref`, `workflow`, `repository`,
   `repository_id`, `repository_owner_id`, `ref_type`, and `event_name`.
   These extra claims are evidence, not RAM condition keys. In a job that
   does not use a reusable workflow, `job_workflow_ref` is expected to be
   absent; record whether it was present and never substitute
   `workflow_ref`. Decode in memory and never print the JWT, its
   signature, or the GitHub token-request credential.
   Prove create-only conflict handling, byte-for-byte
   retries, pointer resolution after a lost receipt, and failure on denied
   STS or an unsupported target. Verify the role cannot delete objects,
   manage ACLs or the bucket, or write outside its documented keys. If the
   rehearsal audience is not `holon-cn-release-mirror` or the subject does
   not exactly match the rehearsal RAM trust policy, keep production
   disabled and escalate to the release owner and operator.
5. Before selecting `aliyun-oss` at all, complete rehearsal, review the
   real redacted claim evidence and exact RAM audience/subject policies,
   and confirm all three environments have been pre-created and pinned to
   `main`. **Keep both manual and automatic production disabled** with
   only the default `sub`. Production requires evidence that RAM can
   exactly match a custom `sub` binding the environment, ref, and workflow
   file, or evidence of equivalent server-side enforcement approved in
   advance by the product owner. Release-owner sign-off, the environment
   rules, and the in-process checks do not substitute for that evidence.
   If neither mechanism is available, production stays disabled. Any
   proposal to enable it by accepting the residual risk must go to the
   operator for an explicit decision; this PR does not grant an exception.

   After those prerequisites are met, keep `HOLON_RELEASE_MIRROR_AUTOMATIC`
   unset, select `aliyun-oss`, and dispatch an already published stable
   tag from `main`. This runs in `aliyun-oss-manual` with required
   reviewers. Run it attended and archive the tag, run URL, and
   verification results. Only after the manual verification passes, set
   `HOLON_RELEASE_MIRROR_AUTOMATIC=1` to open the automatic `workflow_run`
   path through `aliyun-oss`. Keep the
   `aliyun-oss-manual` reviewers on permanently as the break-glass channel;
   never open the automatic path while the first manual production
   verification is still pending. CDN and public download acceptance are
   separate. Do not change the Release workflow to depend on this sync.
6. Verification evidence scope:

   - Fixed objects are verified per object against the upstream Release
     digest by SHA-256 and byte size. ETag is never used as a checksum; a
     multipart ETag is not a content digest.
   - `latest.json` is only ever replaced by a whole-object PUT. What the
     protocol proves is that every reader sees a fully parseable pointer to
     existing, verified objects. The mirror bucket keeps object versioning
     off, so the proof cannot show that no in-place rewrite ever happened;
     do not present the pointer as write-once.
   - The expected object set is the mirrored tag's full asset set plus
     `releases/latest.json` and the lease control object. The mirror role
     has no Delete permission, so objects that should have been removed are
     reported as a deviation rather than deleted. Unplanned objects are a
     blocking finding: stop and escalate to an operator with delete
     authority; never auto-delete or silently ignore them.
   - Keep manual (`aliyun-oss-manual`) and automatic (`aliyun-oss`)
     verification evidence in separate records.

Illustrative production default-subject policy, with a placeholder ARN.
This shows the two separate production subjects, not a workflow restriction
or a policy to apply now. It does not satisfy the production gate in step 5:

```json
{
  "Version": "1",
  "Statement": [{
    "Effect": "Allow",
    "Action": "sts:AssumeRole",
    "Principal": {"Federated": ["<OIDC_PROVIDER_ARN>"]},
    "Condition": {"StringEquals": {
      "oidc:iss": "https://token.actions.githubusercontent.com",
      "oidc:aud": "holon-cn-release-mirror",
      "oidc:sub": [
        "repo:holon-run/holon:environment:aliyun-oss",
        "repo:holon-run/holon:environment:aliyun-oss-manual"
      ]
    }}
  }]
}
```

The rehearsal role uses the same shape with only the
`repo:holon-run/holon:environment:aliyun-oss-rehearsal` subject. Keep the
two roles' policies separate.

In the role's permissions policy, grant `oss:GetObject` and `oss:PutObject`
only on the resources below; `<path>` is empty or the configured prefix
followed by `/`. `GetObject` also covers HEAD; `PutObject` covers both PUT and
AppendObject. Do not grant a bucket-wide wildcard, list, delete, ACL, or
management permissions. RAM cannot make the lock key append-only or turn
`oss:PutObject` into create-only; the lock protocol and request header are
required.

```json
{
  "Version": "1",
  "Statement": [{
    "Effect": "Allow",
    "Action": ["oss:GetObject", "oss:PutObject"],
    "Resource": [
      "acs:oss:*:*:<bucket>/<path>releases/download/*",
      "acs:oss:*:*:<bucket>/<path>releases/latest.json",
      "acs:oss:*:*:<bucket>/<path>.holon-mirror/lease-v1"
    ]
  }]
}
```

To disable new runs, unset the repository target. For rotation or revocation,
disable entry points first, remove the old RAM trust for new exchanges and
revoke its data access or let already issued sessions expire under operator
supervision. Do not assume disabling GitHub cancels in-flight OSS requests.
Validate the new role and trust in rehearsal before re-enabling. The sync
keeps STS credentials only in memory and reports skipped runs, successful
outcomes, and sanitized failures without JWTs, STS credentials or storage
configuration.

Run the offline fixture with:

```bash
python3 -m unittest discover -s tests -p release_mirror_test.py
```

## Pre-Tag Checklist

Before pushing the tag, verify:

- `Cargo.toml` and `Cargo.lock` are aligned with the tag version
- release notes include a concise overview, then list notable features/fixes
  with the related feature or fix PR link on each item; do not use only the
  release-prep PR as the PR reference
- the `.github/workflows/release.yml` "Prepare release notes" heredoc has
  been rewritten for this version, not reused from the previous release
- supported binary assets are Linux amd64, macOS amd64, and macOS arm64
- the release publishes the signed Android APK and AAB plus the universal
  macOS DMG in addition to the Linux and macOS tarballs
- `checksums.txt` will be included with the release assets
- npm packages need no manual bump: the workflow stamps their versions
  from the tag after validating it against `Cargo.toml`
- `make docker-smoke` passes against the production Dockerfile
- the protected `Release E2E` workflow passed for the exact candidate commit
  and intended release tag; a stable promotion may use the beta attestation at
  the identical commit with a matching `<tag>-beta.*` tag
- the release record contains the candidate image digest, actual model route,
  workflow run, and uploaded evidence artifact
- `summary.json`, JUnit, evidence secret scan, and Docker cleanup all passed
- the release workflow verified the matching E2E attestation before publishing
- beta GHCR tags promote the verified candidate digest; stable promotion rebuilds
  the identical commit with the stable version identity and smoke-tests it
- when an upgrade case is available, it used the current recommended release
  through exactly one of `previous_image` or `previous_ref`, and the attestation
  records the resolved image and source
- the host real-data upgrade verification passed for the previous release ->
  candidate pair (`scripts/upgrade-verify-realdata/README.md`): migration,
  preservation, and cross-upgrade memory recall with a real model
- the GHCR image is currently declared as Linux amd64 only
- `Formula/holon.rb` will be generated, and either pushed to
  `holon-run/homebrew-tap` or retained as a workflow artifact when
  `HOMEBREW_TAP_TOKEN` is not configured
- the README quickstart uses installed `holon ...` commands rather than
  `cargo run -- ...` commands
- when provider, context projection, compaction, or prompt-cache behavior
  changed, the ignored live LLM baseline in
  `docs/testing/live-llm-baseline.md` has been run manually with
  `make test-live` or the relevant focused live target
- when the version number or HTTP API surface changed, regenerate the OpenAPI
  snapshot (see below) — never edit `openapi.json` by hand

## OpenAPI Snapshot

A checked-in copy of the generated OpenAPI schema lives at
`docs/website/reference/openapi.json`. The integration test
`openapi_snapshot_matches_generated_schema` verifies that this snapshot matches
the schema generated from the current crate version. Any version bump or HTTP
API change will cause drift.

**Do not edit `openapi.json` by hand.** After bumping the version in
`Cargo.toml`, refresh the checked-in Rust-generated snapshots and verify them:

```bash
make snapshots-refresh
make snapshots-check
```

The first command regenerates the CLI, OpenAPI, HTTP route, and model tool schema
snapshots; the second verifies they match. Review every generated diff before
committing. The OpenAPI output has no trailing newline — adding one manually
causes the snapshot test to fail.

The Web GUI transport types are generated from the same snapshot. Refresh both
artifacts together and verify drift with:

```bash
make transport-types
make transport-types-check
```
