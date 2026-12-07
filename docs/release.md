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

The job skips entirely when the repository variable
`HOLON_RELEASE_MIRROR_TARGET` is unset. It is an opaque target name, not a URL
or a credential. Do not set it yet: this change provides only a local fixture
adapter. For a qualified stable release with the variable set, the job fails
before downloading assets or requesting any mirror write authority. It does
not change the upstream release.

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

A future target adapter must enforce create-only fixed keys and separate
pointer write authority scoped to the target prefix. Require a proven single
writer and short-lived identity (prefer OIDC in a protected `main` environment).
GitHub job concurrency is not proof of origin exclusivity. Do not grant
delete, ACL changes, or infrastructure administration to the sync, or export
credentials to logs or artifacts. Actual storage and CDN acceptance are
separate from the offline fixture:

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
