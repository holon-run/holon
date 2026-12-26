#!/usr/bin/env bash
# Stub-gh tests for scripts/release_notes.sh.
#
# The stable release body must describe its own version. These tests drive
# the generator and the pre-publish gate with fixed GitHub fixtures so the
# "stale body is rejected, this version's body passes" contract stays
# deterministic without live API access.
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="${root}/scripts/release_notes.sh"
workflow="${root}/.github/workflows/release.yml"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

repo=holon-run/holon
tag=v0.65.0
sha=1a42302d7ec751360d26b1f0c07a076b59f7a2e8
prev=v0.64.0

failures=0
case_index=0
case_dir=''

new_case() { # name
  case_index=$((case_index + 1))
  case_dir="${work}/case-${case_index}"
  mkdir -p "${case_dir}/bin"
  export STUB_DIR="$case_dir"
  unset STUB_COMPARE_EXIT STUB_RELEASE_LIST_EXIT
  cat > "${case_dir}/bin/gh" <<'STUB'
#!/usr/bin/env bash
args="$*"
case "$args" in
  *"release list"*)
    if [ -n "${STUB_RELEASE_LIST_EXIT:-}" ]; then
      printf 'release list unavailable\n' >&2
      exit "${STUB_RELEASE_LIST_EXIT}"
    fi
    jq -r '.[] | .tagName' "${STUB_DIR}/releases.json"
    ;;
  *"api"*"/compare/"*)
    # gh --paginate concatenates one JSON document per page.
    printf '%s\n' "$*" > "${STUB_DIR}/compare-args"
    if [ -n "${STUB_COMPARE_EXIT:-}" ]; then
      printf 'compare unavailable\n' >&2
      exit "${STUB_COMPARE_EXIT}"
    fi
    cat "${STUB_DIR}/compare.json"
    ;;
  *"release view"*)
    printf '%s\n' "$2" > "${STUB_DIR}/viewed-tag"
    cat "${STUB_DIR}/previous-body.md"
    ;;
  *) printf 'unexpected gh args: %s\n' "$args" >&2; exit 64 ;;
esac
STUB
  chmod +x "${case_dir}/bin/gh"
  # Newest first, as `gh release list` orders them.
  printf '[{"tagName":"%s"},{"tagName":"%s"},{"tagName":"v0.63.0"}]\n' "$tag" "$prev" > "${case_dir}/releases.json"
  printf 'Previous release body for %s.\n' "$prev" > "${case_dir}/previous-body.md"
}

run_path() { PATH="${case_dir}/bin:${PATH}"; }

page() { # offset ahead_by subjects-json
  jq -n --argjson offset "$1" --argjson ahead "$2" --argjson subjects "$3" '
    def sha40: tostring | ("000000000000000000000000000000000000000" + .)[-40:];
    {status: "ahead", ahead_by: $ahead, total_commits: $ahead,
     commits: [range($subjects | length) | . as $i
               | {sha: (($offset + $i + 1) | sha40), commit: {message: $subjects[$i]}}]}'
}

# Seven commits over two pages: five squash merges, one merge commit, one
# direct commit.
write_compare() { # case-dir [truncated]
  local first second
  first="$(page 0 7 '[
    "feat(provider): add built-in trustedrouter provider (#4747)",
    "fix(runtime): degrade over-budget inline images to path references (#4311)",
    "perf(runtime): move pure reads off the writer queue (#4000)",
    "docs(release): describe the stable promotion channel (#4400)"]')"
  second="$(page 4 7 '[
    "chore(deps): bump the toolchain (#4500)",
    "Merge pull request #4550 from holon-run/fix-flaky-step",
    "Revert \"chore(ci): retry the flaky step\""]')"
  if [ "${2:-}" = "truncated" ]; then
    printf '%s\n' "$first" > "$1/compare.json"
  else
    printf '%s\n%s\n' "$first" "$second" > "$1/compare.json"
  fi
}

generate() { # out extra-args...
  local out="$1"
  shift
  run_path
  bash "$script" generate --repo "$repo" --tag "$tag" --sha "$sha" --out "$out" "$@"
}

verify() { # body extra-args...
  local body="$1"
  shift
  run_path
  bash "$script" verify --tag "$tag" --sha "$sha" --body "$body" "$@"
}

assert_eq() { # label expected actual
  if [ "$2" != "$3" ]; then
    printf 'FAIL %s: expected %q, got %q\n' "$1" "$2" "$3" >&2
    failures=$((failures + 1))
  fi
}

assert_contains() { # label haystack needle
  case "$2" in
    *"$3"*) ;;
    *)
      printf 'FAIL %s: %q does not contain %q\n' "$1" "$2" "$3" >&2
      failures=$((failures + 1))
      ;;
  esac
}

assert_not_contains() { # label haystack needle
  case "$2" in
    *"$3"*)
      printf 'FAIL %s: %q must not contain %q\n' "$1" "$2" "$3" >&2
      failures=$((failures + 1))
      ;;
  esac
}

expect_fail() { # label command...
  local label="$1" out
  shift
  if out="$("$@" 2>&1)"; then
    printf 'FAIL %s: expected a failure, got success\n' "$label" >&2
    failures=$((failures + 1))
  elif [ -n "${EXPECT_MESSAGE:-}" ]; then
    assert_contains "$label reason" "$out" "$EXPECT_MESSAGE"
    unset EXPECT_MESSAGE
  fi
}

# 1. The body is generated from the previous stable release..tag window and
#    rendered from every compare page.
new_case
write_compare "$case_dir"
out="${case_dir}/notes.md"
generate "$out" --previous-tag-out "${case_dir}/prev.txt" >"${case_dir}/generate.log" 2>&1
assert_eq 'generate exit' 0 "$?"
assert_eq 'previous tag' "$prev" "$(cat "${case_dir}/prev.txt")"
assert_contains 'compare window' "$(cat "${case_dir}/compare-args")" "repos/${repo}/compare/${prev}...${sha}"
body="$(cat "$out")"
assert_contains 'window header' "$body" "## Changes since ${prev}"
assert_contains 'version header' "$body" "Release \`${tag}\` at \`${sha:0:12}\` contains 6 pull requests and 1 direct commits since \`${prev}\`."
assert_contains 'comparison link' "$body" "[Full comparison](https://github.com/${repo}/compare/${prev}...${tag})"
assert_contains 'features' "$body" "- feat(provider): add built-in trustedrouter provider ([#4747](https://github.com/${repo}/pull/4747))"
assert_contains 'fixes' "$body" "- fix(runtime): degrade over-budget inline images to path references ([#4311](https://github.com/${repo}/pull/4311))"
assert_contains 'performance' "$body" "- perf(runtime): move pure reads off the writer queue ([#4000](https://github.com/${repo}/pull/4000))"
assert_contains 'merge commit' "$body" "- Merge pull request #4550 from holon-run/fix-flaky-step ([#4550](https://github.com/${repo}/pull/4550))"
direct_sha="$(printf '0%.0s' {1..39})7"
assert_contains 'direct commit' "$body" "- Revert \"chore(ci): retry the flaky step\" ([<${direct_sha:0:7}>](https://github.com/${repo}/commit/${direct_sha}))"
assert_not_contains 'features come first' "${body%%### Features*}" '### Fixes'
assert_not_contains 'fixes come before performance' "${body%%### Fixes*}" '### Performance'
assert_contains 'install tag' "$body" "https://github.com/${repo}/releases/download/${tag}/holon-android-${tag}.apk"
assert_contains 'docker tag' "$body" "docker pull ghcr.io/holon-run/holon:0.65.0"
assert_not_contains 'unsubstituted tag' "$body" 'GITHUB_REF_NAME'
assert_not_contains 'escaped backticks' "$body" '\`'

# 2. The generated body passes the pre-publish gate.
verify "$out" --previous-tag "$prev" --previous-body "${case_dir}/previous-body.md" >/dev/null 2>&1
assert_eq 'verify generated body' 0 "$?"

# 3. A heredoc carried over from an earlier release is rejected even though
#    its install links mention the target tag.
cat > "${case_dir}/stale.md" <<EOF
This release lands the runtime-reliability milestone. The serialized shared writer is unloaded.

## Install

Download [\`holon-android-${tag}.apk\`](https://github.com/${repo}/releases/download/${tag}/holon-android-${tag}.apk) on your device.
EOF
EXPECT_MESSAGE='missing the generated header'
expect_fail 'stale heredoc body' verify "${case_dir}/stale.md"

# 4. A body generated for another version or another commit is rejected.
new_case
write_compare "$case_dir"
other="${case_dir}/other.md"
run_path
bash "$script" generate --repo "$repo" --tag "$prev" --sha "$sha" --out "$other" >/dev/null 2>&1
EXPECT_MESSAGE='missing the generated header'
expect_fail 'other version body' verify "$other"
bash "$script" generate --repo "$repo" --tag "$tag" --sha "$sha" --out "${case_dir}/notes-ref.md" >/dev/null 2>&1
sed "s/${sha:0:12}/000000000000/" "${case_dir}/notes-ref.md" > "${case_dir}/wrong-sha.md"
EXPECT_MESSAGE='missing the generated header'
expect_fail 'other commit body' verify "${case_dir}/wrong-sha.md"

# 5. A body identical to the previous stable release body is rejected.
cp "${case_dir}/notes-ref.md" "${case_dir}/previous-copy.md"
EXPECT_MESSAGE='identical to the previous stable release body'
expect_fail 'reused previous body' verify "${case_dir}/notes-ref.md" --previous-body "${case_dir}/previous-copy.md"

# 6. The window clause must name the previous release being verified.
EXPECT_MESSAGE='does not cover the window since'
expect_fail 'window mismatch' verify "${case_dir}/notes-ref.md" --previous-tag v0.63.0

# 7. A curated overview is optional and keyed by tag; an empty one fails.
new_case
write_compare "$case_dir"
printf '## Overview\n\nCurated overview.\n' > "${case_dir}/summary.md"
generate "${case_dir}/with-summary.md" --summary-file "${case_dir}/summary.md" >/dev/null 2>&1
assert_eq 'generate with summary exit' 0 "$?"
summary_body="$(cat "${case_dir}/with-summary.md")"
assert_contains 'summary prepended' "$summary_body" "$(printf '## Overview\n\nCurated overview.\n\n## Changes since %s' "$prev")"
generate "${case_dir}/no-summary.md" --summary-file "${case_dir}/missing.md" >/dev/null 2>&1
assert_eq 'generate without summary exit' 0 "$?"
assert_eq 'no summary starts with the window' "## Changes since ${prev}" "$(head -n 1 "${case_dir}/no-summary.md")"
: > "${case_dir}/empty.md"
EXPECT_MESSAGE='is empty'
expect_fail 'empty summary' generate "${case_dir}/empty-out.md" --summary-file "${case_dir}/empty.md"

# 8. Missing or truncated window data fails closed instead of publishing
#    partial notes.
new_case
write_compare "$case_dir" truncated
EXPECT_MESSAGE='refusing to publish truncated notes'
expect_fail 'truncated compare' generate "${case_dir}/truncated.md"
new_case
write_compare "$case_dir"
export STUB_COMPARE_EXIT=502
EXPECT_MESSAGE='cannot compare'
expect_fail 'compare unavailable' generate "${case_dir}/unavailable.md"
unset STUB_COMPARE_EXIT
new_case
write_compare "$case_dir"
printf '[{"tagName":"%s"}]\n' "$tag" > "${case_dir}/releases.json"
EXPECT_MESSAGE='no previous stable release'
expect_fail 'no previous stable release' generate "${case_dir}/no-previous.md"
new_case
write_compare "$case_dir"
export STUB_RELEASE_LIST_EXIT=502
EXPECT_MESSAGE='cannot list stable releases'
expect_fail 'release list unavailable' generate "${case_dir}/no-list.md"
unset STUB_RELEASE_LIST_EXIT

# 9. Re-running an older tag after a newer stable release exists is
#     refused: the newer release is selected as the previous tag and the
#     compare against it is not ahead.
new_case
printf '[{"tagName":"v0.66.0"},{"tagName":"%s"},{"tagName":"%s"}]\n' "$tag" "$prev" > "${case_dir}/releases.json"
printf '{"status":"behind","ahead_by":0,"total_commits":0,"commits":[]}\n' > "${case_dir}/compare.json"
EXPECT_MESSAGE="compare v0.66.0...${sha} is not ahead (status: behind)"
expect_fail 'older tag rerun' generate "${case_dir}/older-rerun.md"
assert_contains 'older tag rerun window' "$(cat "${case_dir}/compare-args")" "repos/${repo}/compare/v0.66.0...${sha}"

# 10. The gate rejects missing or empty bodies.
new_case
EXPECT_MESSAGE='is empty'
expect_fail 'empty body' verify /dev/null
EXPECT_MESSAGE='is empty'
expect_fail 'missing body file' verify "${case_dir}/does-not-exist.md"

# 11. Workflow wiring: notes are generated and verified in the E2E gate job
#     before any build starts, re-verified before publishing, and the static
#     heredoc and the beta notes path are untouched.
generate_line="$(awk '/release_notes.sh generate/ { print NR; exit }' "$workflow")"
build_line="$(awk '/^  build:/ { print NR; exit }' "$workflow")"
release_line="$(awk '/^  release:/ { print NR; exit }' "$workflow")"
if [ -z "$generate_line" ] || [ "$generate_line" -ge "$build_line" ]; then
  printf 'FAIL notes are not generated before the build jobs\n' >&2
  failures=$((failures + 1))
fi
if ! awk -v start="$release_line" 'NR >= start && /release_notes.sh verify/ { found = 1 } END { exit !found }' "$workflow"; then
  printf 'FAIL the release job does not re-verify the notes\n' >&2
  failures=$((failures + 1))
fi
assert_not_contains 'static heredoc removed' "$(cat "$workflow")" 'cat > release-notes.md <<EOF'
stable_publish="$(awk '/^  release:/ { in_release = 1 } in_release && /^          body_path:/ { print $2; exit }' "$workflow")"
assert_eq 'stable publish body' 'release-notes/stable-release-notes.md' "$stable_publish"
assert_contains 'beta notes step kept' "$(cat "$workflow")" 'name: Prepare beta release notes'
assert_contains 'beta publish body kept' "$(cat "$workflow")" 'body_path: beta-release-notes.md'
# The release job downloads `release-*` assets into dist-artifacts, so the
# notes artifact must not match that pattern.
notes_artifact="$(awk '/Upload verified stable release notes/ { found = 1; next } found && /^ +name:/ { print $2; exit }' "$workflow")"
assert_eq 'notes artifact name' 'stable-release-notes' "$notes_artifact"
case "$notes_artifact" in
  release-*)
    printf 'FAIL the notes artifact name collides with the release-* download: %s\n' "$notes_artifact" >&2
  failures=$((failures + 1))
    ;;
esac

if [ "$failures" -ne 0 ]; then
  printf '%d release notes test(s) failed\n' "$failures" >&2
  exit 1
fi
printf 'release notes: %d case(s) passed\n' "$case_index"
