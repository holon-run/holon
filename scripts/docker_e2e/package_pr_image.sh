#!/usr/bin/env bash
# Package the Linux PR scheduler binary with the same user, packages, default stack, and entrypoint as production.
set -euo pipefail

binary="${HOLON_PR_BINARY:-target/ci-scheduler/holon}"
image_tag="${HOLON_PR_IMAGE_TAG:-holon:ci-pr-scheduler}"

revision="$(git rev-parse HEAD)"
[[ "$revision" == "$GITHUB_SHA" && -z "$(git status --porcelain)" ]] || {
  echo "Expected a clean checkout of $GITHUB_SHA" >&2
  exit 1
}
stage="$(mktemp -d "$RUNNER_TEMP/holon-pr.XXXXXXXX")"
strip --strip-debug -o "$stage/holon" "$binary"
# Only send the executable to BuildKit. Keep the final stage in one place.
[[ "$(grep -c '^FROM .* AS runtime$' Dockerfile)" == 1 ]]
{
  echo 'FROM scratch AS rust-builder'
  echo 'COPY --chmod=755 holon /tmp/holon'
  sed -n '/^FROM .* AS runtime$/,$p' Dockerfile
} > "$stage/Dockerfile"

docker build --build-arg "OCI_REVISION=$revision" --tag "$image_tag" "$stage"
version="$(docker run --rm "$image_tag" --version)"
[[ "$version" == *"(${revision:0:12})" ]] || {
  echo "Unexpected binary version: $version" >&2
  exit 1
}
scripts/docker-smoke.sh "$image_tag"
