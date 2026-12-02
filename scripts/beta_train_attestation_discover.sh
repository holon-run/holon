#!/usr/bin/env bash
# Discover the Release E2E run dispatched for the current beta-train candidate.
#
# GitHub's workflow-runs REST list can lag several minutes behind a fresh
# `workflow_dispatch`. On 2026-12-02 the dispatched run existed and was
# in_progress, yet it stayed absent from the list index for more than five
# minutes, so a single 30x10s REST poll failed the release gate.
#
# This helper polls two independent read paths:
#   1. REST list: the numeric run id is `id`.
#   2. `gh run list --json`: the same numeric id is exposed as `databaseId`
#      (there is no `id` field there; do not mix the two field names).
#
# Both paths bind the run to THIS dispatch with `created_at >= DISPATCH_AT`.
# It never falls back to "latest run". The caller must still verify the
# release-e2e attestation artifact, which embeds the candidate SHA and tag.
#
# Required env:
#   GITHUB_REPOSITORY  owner/repo
#   DISPATCH_AT        UTC timestamp captured immediately before the dispatch
# Optional env:
#   WORKFLOW_FILE      default release-e2e.yml
#   MAX_ATTEMPTS       default 52
#   FAST_ATTEMPTS      default 30
#   FAST_INTERVAL_SECS default 10
#   SLOW_INTERVAL_SECS default 30
#   POLL_INTERVAL_SECS fixed interval override (tests set 0)
#
# Default budget (52 attempts): 29*10s + 22*30s = 950s (~15m50s).
#
# stdout, on success:
#   run_id=<numeric id>
#   source=rest|run-list
# stderr: one diagnostic line per attempt, then a GitHub ::error:: on failure.
set -uo pipefail

DEFAULT_MAX_ATTEMPTS=52
DEFAULT_FAST_ATTEMPTS=30
DEFAULT_FAST_INTERVAL_SECS=10
DEFAULT_SLOW_INTERVAL_SECS=30

repo="${GITHUB_REPOSITORY:-}"
dispatch_at="${DISPATCH_AT:-}"
workflow="${WORKFLOW_FILE:-release-e2e.yml}"
max_attempts="${MAX_ATTEMPTS:-$DEFAULT_MAX_ATTEMPTS}"
fast_attempts="${FAST_ATTEMPTS:-$DEFAULT_FAST_ATTEMPTS}"
fast_interval="${FAST_INTERVAL_SECS:-$DEFAULT_FAST_INTERVAL_SECS}"
slow_interval="${SLOW_INTERVAL_SECS:-$DEFAULT_SLOW_INTERVAL_SECS}"
fixed_interval="${POLL_INTERVAL_SECS:-}"

if [ -z "$repo" ] || [ -z "$dispatch_at" ]; then
  echo "beta_train_attestation_discover: GITHUB_REPOSITORY and DISPATCH_AT are required" >&2
  exit 2
fi
case "$max_attempts" in
  '' | *[!0-9]*)
    echo "beta_train_attestation_discover: MAX_ATTEMPTS must be a positive integer" >&2
    exit 2
    ;;
esac
if [ "$max_attempts" -le 0 ]; then
  echo "beta_train_attestation_discover: MAX_ATTEMPTS must be a positive integer" >&2
  exit 2
fi

err_dir="$(mktemp -d)"
trap 'rm -rf "$err_dir"' EXIT

one_line() { tr '\n' ' ' | sed 's/[[:space:]]*$//' | cut -c1-240; }

count_lines() { # text
  if [ -z "$1" ]; then
    printf '0'
  else
    printf '%s\n' "$1" | wc -l | tr -d ' '
  fi
}

sleep_after() { # attempt
  local attempt="$1" interval
  if [ -n "$fixed_interval" ]; then
    interval="$fixed_interval"
  elif [ "$attempt" -lt "$fast_attempts" ]; then
    interval="$fast_interval"
  else
    interval="$slow_interval"
  fi
  sleep "$interval"
}

attempt=1
while [ "$attempt" -le "$max_attempts" ]; do
  rest_err=''
  list_err=''
  rest_json=''
  list_json=''
  if rest_json="$(gh api "repos/${repo}/actions/workflows/${workflow}/runs?event=workflow_dispatch&per_page=30" 2>"${err_dir}/rest")"; then
    rest_ok=true
  else
    rest_ok=false
    rest_err="$(one_line < "${err_dir}/rest")"
    rest_json=''
  fi
  if list_json="$(gh run list --repo "$repo" --workflow "$workflow" --event workflow_dispatch --limit 30 --json databaseId,createdAt 2>"${err_dir}/list")"; then
    list_ok=true
  else
    list_ok=false
    list_err="$(one_line < "${err_dir}/list")"
    list_json=''
  fi

  # REST list exposes the run id as `id`.
  rest_bound="$(printf '%s' "$rest_json" | jq -r --arg at "$dispatch_at" '
    if type == "object" and (.workflow_runs | type) == "array" then
      .workflow_runs[]
      | select((.created_at // "") >= $at)
      | [(.id | tostring), .created_at] | @tsv
    else empty end' 2>/dev/null)" || rest_bound=''
  rest_meta="$(printf '%s' "$rest_json" | jq -r '
    if type == "object" and (.workflow_runs | type) == "array" then
      (.workflow_runs | map({created_at: (.created_at // "")})) as $runs
      | "\($runs | length)\t\(if ($runs | length) == 0 then "none" else ($runs | map(.created_at) | max) end)"
    else "invalid\tnone" end' 2>/dev/null)" || rest_meta=$'invalid\tnone'

  # `gh run list --json` exposes the same numeric id as `databaseId`.
  list_bound="$(printf '%s' "$list_json" | jq -r --arg at "$dispatch_at" '
    if type == "array" then
      .[]
      | select((.createdAt // "") >= $at and .databaseId != null)
      | [(.databaseId | tostring), .createdAt] | @tsv
    else empty end' 2>/dev/null)" || list_bound=''
  list_meta="$(printf '%s' "$list_json" | jq -r '
    if type == "array" then
      "\(length)\t\(if length == 0 then "none" else (map(.createdAt // "") | max) end)"
    else "invalid\tnone" end' 2>/dev/null)" || list_meta=$'invalid\tnone'

  IFS=$'\t' read -r rest_count rest_latest <<<"$rest_meta"
  IFS=$'\t' read -r list_count list_latest <<<"$list_meta"
  rest_bound_count="$(count_lines "$rest_bound")"
  list_bound_count="$(count_lines "$list_bound")"

  printf 'beta_train_attestation_discover: attempt %s/%s: rest(ok=%s,visible=%s,latest=%s,bound=%s,err=%s) run-list(ok=%s,visible=%s,latest=%s,bound=%s,err=%s)\n' \
    "$attempt" "$max_attempts" \
    "$rest_ok" "${rest_count:-0}" "${rest_latest:-none}" "$rest_bound_count" "${rest_err:-none}" \
    "$list_ok" "${list_count:-0}" "${list_latest:-none}" "$list_bound_count" "${list_err:-none}" >&2

  if [ -n "$rest_bound" ] || [ -n "$list_bound" ]; then
    candidates="${err_dir}/candidates"
    : > "$candidates"
    if [ -n "$rest_bound" ]; then
      printf '%s\n' "$rest_bound" | awk -F'\t' 'NF >= 2 { print $2 "\t" $1 "\trest" }' >> "$candidates"
    fi
    if [ -n "$list_bound" ]; then
      printf '%s\n' "$list_bound" | awk -F'\t' 'NF >= 2 { print $2 "\t" $1 "\trun-list" }' >> "$candidates"
    fi
    # Earliest run at/after dispatch_at is the one this dispatch created; a
    # later run belongs to a different dispatch and must not steal the binding.
    best="$(sort -k1,1 -k2,2n "$candidates" | head -n 1)"
    if [ -n "$best" ]; then
      IFS=$'\t' read -r best_created best_id best_source <<<"$best"
      echo "beta_train_attestation_discover: bound run ${best_id} created_at=${best_created} via ${best_source}" >&2
      printf 'run_id=%s\nsource=%s\n' "$best_id" "$best_source"
      exit 0
    fi
  fi

  if [ "$attempt" -lt "$max_attempts" ]; then
    sleep_after "$attempt"
  fi
  attempt=$((attempt + 1))
done

echo "::error::no Release E2E run created at or after ${dispatch_at}; refusing to tag an unverified candidate (workflow=${workflow}, attempts=${max_attempts})" >&2
exit 1
