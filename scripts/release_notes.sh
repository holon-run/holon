#!/usr/bin/env bash
# Stable release notes: generate the GitHub Release body from this tag's own
# commit window, and verify a body before it is published.
#
#   release_notes.sh generate --repo R --tag T --sha S --out FILE
#                       [--summary-file FILE] [--previous-tag-out FILE]
#   release_notes.sh verify   --tag T --sha S --body FILE
#                       [--previous-tag T] [--previous-body FILE]
#
# The stable body is never static text. `generate` lists every pull request and
# direct commit between the previous stable release and the tagged commit, so a
# stable tag promoted onto a beta candidate (same commit, no release-prep
# commit) still gets notes for its own window. An optional curated overview at
# docs/release-notes/<tag>.md is prepended when it exists at the tagged commit.
#
# `verify` fails unless the body carries the header `generate` writes for
# exactly this tag and commit and, when a previous stable body is supplied,
# differs from it. A heredoc carried over from an earlier release passes
# neither check.
set -euo pipefail

fail() { # message
  printf 'release_notes: %s\n' "$1" >&2
  exit 1
}

short_sha() { # sha
  printf '%s' "${1:0:12}"
}

# Commits -> JSON lines of {kind, number, subject, sha} keyed for rendering.
# A squash-merge subject ends with "(#N)"; a merge commit starts with
# "Merge pull request #N"; anything else is a direct commit.
classify_commits() { # repo
  jq -c --arg repo "$1" '
    def pr_number:
      if test("\\(#[0-9]+\\)$") then capture("\\(#(?<n>[0-9]+)\\)$").n
      else capture("^Merge pull request #(?<n>[0-9]+) ").n end;
    def is_pr: test("\\(#[0-9]+\\)$") or test("^Merge pull request #[0-9]+ ");
    .[] | . as $c
    | (.commit.message | split("\n")[0]) as $subject
    | if ($subject | is_pr) then
        {kind: "pr", number: ($subject | pr_number), subject: $subject, sha: $c.sha}
      else
        {kind: "direct", number: "", subject: $subject, sha: $c.sha}
      end'
}

# Classification -> {group, item} JSON lines. Groups follow the conventional
# commit prefix; anything unrecognized lands in "Other changes".
group_items() { # repo
  jq -c --arg repo "$1" '
    def group_of:
      ((capture("^(?<type>[a-z]+)(\\([^)]*\\))?!?: ")?) // null) as $m
      | if $m == null then "other"
        elif $m.type == "feat" then "feat"
        elif $m.type == "fix" then "fix"
        elif $m.type == "perf" then "perf"
        else "other" end;
    def item:
      . as $i | $i.subject as $s
      | (if $i.kind == "pr" then "https://github.com/" + $repo + "/pull/" + $i.number
         else "https://github.com/" + $repo + "/commit/" + $i.sha end) as $url
      | if $i.kind == "pr" then
        (if ($s | test("\\s*\\(#" + $i.number + "\\)$")) then ($s | sub("\\s*\\(#" + $i.number + "\\)$"; " ([#" + $i.number + "](" + $url + "))"))
         else ($s + " ([#" + $i.number + "](" + $url + "))") end)
      else
        ($s + " ([<" + ($i.sha[0:7]) + ">](" + $url + "))")
      end;
    . as $i | {group: ($i.subject | group_of), item: ("- " + ($i | item))}'
}

group_title() { # group
  case "$1" in
    feat) echo "Features" ;;
    fix) echo "Fixes" ;;
    perf) echo "Performance" ;;
    *) echo "Other changes" ;;
  esac
}

render_static_sections() { # tag
  local template
  template="$(cat <<'EOF'
Supported binary assets for this release are Linux amd64, macOS amd64, macOS arm64, and Android. The macOS app DMG is a universal binary supporting both x86_64 and arm64. The Linux amd64 binary supports Ubuntu 22.04 or newer (glibc 2.35 or newer). The signed Android APK requires Android 8.0 (API 26) or newer; the AAB is for store submission, not direct installation.

## Install

Android:

Download [`holon-android-${GITHUB_REF_NAME}.apk`](https://github.com/holon-run/holon/releases/download/${GITHUB_REF_NAME}/holon-android-${GITHUB_REF_NAME}.apk) on your device and allow installation from the download source. Future official APKs use the same signing identity and upgrade in place. Existing debug-signed installations require a one-time reinstall; uninstalling removes their local sessions, drafts, and outbox.

Homebrew:

```bash
brew tap holon-run/tap
brew install holon
```

Direct binary:

```bash
curl -L "https://github.com/holon-run/holon/releases/download/${GITHUB_REF_NAME}/holon-linux-amd64.tar.gz" | tar -xz
chmod +x holon
./holon --help
```

Replace `holon-linux-amd64.tar.gz` with `holon-darwin-amd64.tar.gz` or `holon-darwin-arm64.tar.gz` on macOS.

Docker:

```bash
docker pull ghcr.io/holon-run/holon:${GITHUB_REF_NAME#v}
```
EOF
)"
  # Substitute the longer `${TAG#v}` form first so the plain form cannot
  # rewrite the inside of it.
  template="${template//"\${GITHUB_REF_NAME#v}"/"${1#v}"}"
  template="${template//"\${GITHUB_REF_NAME}"/"$1"}"
  printf '%s\n' "$template"
}

cmd_generate() {
  local repo tag sha out summary_file previous_tag_out="" previous_tag=""
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --repo) repo="$2"; shift 2 ;;
      --tag) tag="$2"; shift 2 ;;
      --sha) sha="$2"; shift 2 ;;
      --out) out="$2"; shift 2 ;;
      --summary-file) summary_file="$2"; shift 2 ;;
      --previous-tag-out) previous_tag_out="$2"; shift 2 ;;
      *) fail "generate: unknown argument $1" ;;
    esac
  done
  if [ -z "${repo:-}" ] || [ -z "${tag:-}" ] || [ -z "${sha:-}" ] || [ -z "${out:-}" ]; then
    fail "generate requires --repo, --tag, --sha and --out"
  fi

  # The latest stable release that is not this tag: a resumed run for an
  # already-published tag must still compare against the release before it.
  local tags
  tags="$(gh release list --repo "$repo" --exclude-drafts --exclude-pre-releases --limit 10 \
    --json tagName --jq '.[].tagName')" || fail "cannot list stable releases for ${repo}"
  previous_tag="$(printf '%s\n' "$tags" | awk -v t="$tag" '$0 != t { print; exit }')"
  [ -n "$previous_tag" ] || fail "no previous stable release found before ${tag}"
  [ -n "$previous_tag_out" ] && printf '%s\n' "$previous_tag" > "$previous_tag_out"

  # --paginate concatenates one JSON document per page; jq -s flattens them.
  local pages commits count ahead_by status
  pages="$(gh api --paginate "repos/${repo}/compare/${previous_tag}...${sha}")" \
    || fail "cannot compare ${previous_tag}...${sha}"
  commits="$(printf '%s\n' "$pages" | jq -cs 'map(.commits[])')" \
    || fail "cannot parse the compare response for ${previous_tag}...${sha}"
  status="$(jq -r '.[0].status // ""' <<<"$(printf '%s\n' "$pages" | jq -cs '.')")"
  ahead_by="$(printf '%s\n' "$pages" | jq -cs '.[0].ahead_by // 0')"
  count="$(printf '%s\n' "$commits" | jq 'length')"
  [ "$status" = "ahead" ] || fail "compare ${previous_tag}...${sha} is not ahead (status: ${status:-unknown})"
  [ "$count" -eq "$ahead_by" ] \
    || fail "compare ${previous_tag}...${sha} returned ${count} of ${ahead_by} commits; refusing to publish truncated notes"

  # Optional curated overview, keyed by tag so it can never be reused for
  # another version.
  local summary=""
  if [ -n "${summary_file:-}" ] && [ -f "$summary_file" ]; then
    summary="$(tr -d '[:space:]' < "$summary_file" | wc -c)"
    if [ "$summary" -eq 0 ]; then
      fail "summary file ${summary_file} is empty"
    fi
    summary="$(cat "$summary_file")"
  fi

  local classified grouped group items pr_count direct_count
  classified="$(classify_commits "$repo" <<<"$commits")"
  grouped="$(group_items "$repo" <<<"$classified")"
  pr_count="$(printf '%s\n' "$classified" | jq -s 'map(select(.kind == "pr")) | length')"
  direct_count="$(printf '%s\n' "$classified" | jq -s 'map(select(.kind == "direct")) | length')"

  {
    if [ -n "$summary" ]; then
      printf '%s\n\n' "$summary"
    fi
    echo "## Changes since ${previous_tag}"
    echo
    echo "Release \`${tag}\` at \`$(short_sha "$sha")\` contains ${pr_count} pull requests and ${direct_count} direct commits since \`${previous_tag}\`. [Full comparison](https://github.com/${repo}/compare/${previous_tag}...${tag})"
    echo
    for group in feat fix perf other; do
      items="$(printf '%s\n' "$grouped" | jq -r --arg g "$group" 'select(.group == $g) | .item')"
      if [ -z "$items" ]; then
        continue
      fi
      echo "### $(group_title "$group")"
      echo
      printf '%s\n' "$items"
      echo
    done
    render_static_sections "$tag"
  } > "$out"
  printf 'release_notes: generated %s for %s at %s (%s pull requests, %s direct commits since %s)\n' \
    "$out" "$tag" "$(short_sha "$sha")" "$pr_count" "$direct_count" "$previous_tag"
}

cmd_verify() {
  local tag sha body previous_tag="" previous_body=""
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --tag) tag="$2"; shift 2 ;;
      --sha) sha="$2"; shift 2 ;;
      --body) body="$2"; shift 2 ;;
      --previous-tag) previous_tag="$2"; shift 2 ;;
      --previous-body) previous_body="$2"; shift 2 ;;
      *) fail "verify: unknown argument $(printf '%q' "$1")" ;;
    esac
  done
  if [ -z "${tag:-}" ] || [ -z "${sha:-}" ] || [ -z "${body:-}" ]; then
      fail "verify requires --tag, --sha and --body"
  fi
  [ -s "$body" ] || fail "release body ${body} is empty"

  local header
  header="Release \`${tag}\` at \`${sha:0:12}\` contains "
  grep -Fq -- "$header" "$body" \
    || fail "release body does not describe ${tag} at ${sha:0:12}: missing the generated header"
  if [ -n "$previous_tag" ]; then
    grep -Fq -- " direct commits since \`${previous_tag}\`." "$body" \
      || fail "release body does not cover the window since ${previous_tag}"
  fi
  if [ -n "$previous_body" ]; then
    if cmp -s "$body" "$previous_body"; then
      fail "release body is identical to the previous stable release body"
    fi
  fi
  printf 'release_notes: body verified for %s at %s\n' "$tag" "${sha:0:12}"
}

case "${1:-}" in
  generate) shift; cmd_generate "$@" ;;
  verify) shift; cmd_verify "$@" ;;
  *) fail "usage: release_notes.sh generate|verify ..." ;;
esac
