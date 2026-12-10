#!/usr/bin/env bash
set -euo pipefail

if [[ ${1:-} != run ]]; then
  if [[ -z ${HOLON_E2E_DEADLINE:-} ]]; then
    exec bash "$0" run 3
  fi

  remaining=$((HOLON_E2E_DEADLINE - $(date +%s)))
  if (( remaining <= 0 )); then
    echo 'HOLON_WEB_E2E_BUDGET_EXHAUSTED'
    exit 1
  fi
  # GitHub's manual cancellation uses INT/TERM, not ALRM. The verbose ALRM
  # line is evidence of expiry even if the child cannot finish its reports.
  export LC_ALL=C
  exec timeout --verbose --signal=ALRM --kill-after=15s "${remaining}s" bash "$0" run 1
fi

echo '::group::Install dependencies and build SDKs'
npm ci
(cd ../../packages/conversation-sdk && npm ci && npm run build)
make -C ../.. api-sdk
echo '::endgroup::'

echo '::group::Install Chromium'
# Retain the DNS/apt retry for transient runner failures (#4044).
for attempt in 1 2 3; do
  if npx playwright install --with-deps chromium; then
    break
  fi
  echo "Install Chromium attempt ${attempt}/3 failed"
  if (( attempt == 3 )); then
    echo "::error::Install Chromium failed after 3 attempts (see #4044)"
    exit 1
  fi
  sleep "$((attempt * 20))"
done
echo '::endgroup::'

echo '::group::Build daemon and assets'
(cd ../.. && cargo build --bin holon)
npm run build
npm run build:e2e:real-daemon
echo '::endgroup::'

npm run test:e2e:real-daemon -- --workers=1 --repeat-each="$2"
