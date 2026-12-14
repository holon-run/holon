#!/usr/bin/env bash
# Package the Linux PR binary with the same user, packages and entrypoint as production.
set -euo pipefail

revision="$(git rev-parse HEAD)"
[[ "$revision" == "$GITHUB_SHA" && -z "$(git status --porcelain)" ]] || {
  echo "Expected a clean checkout of $GITHUB_SHA" >&2
  exit 1
}
stage="$(mktemp -d "$RUNNER_TEMP/holon-pr.XXXXXXXX")"
strip --strip-debug -o "$stage/holon" target/debug/holon
# Only send the executable to BuildKit. Keep the final stage in one place.
[[ "$(grep -c '^FROM .* AS runtime$' Dockerfile)" == 1 ]]
{
  echo 'FROM scratch AS rust-builder'
  echo 'COPY --chmod=755 holon /tmp/holon'
  sed -n '/^FROM .* AS runtime$/,$p' Dockerfile
  # Unoptimized Tokio futures need more worker stack during child supervision.
  echo
  echo 'ENV RUST_MIN_STACK=16777216'
} > "$stage/Dockerfile"

docker build --build-arg "OCI_REVISION=$revision" --tag holon:ci-pr "$stage"
version="$(docker run --rm holon:ci-pr --version)"
[[ "$version" == *"(${revision:0:12})" ]] || {
  echo "Unexpected binary version: $version" >&2
  exit 1
}
scripts/docker-smoke.sh holon:ci-pr
