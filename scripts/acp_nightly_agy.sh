#!/bin/sh
set -eu

# The ACP profile filters arbitrary environment variables, so set the
# updater switch at the final exec boundary. Refuse execution without NNP.
if ! /usr/bin/grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/self/status; then
    exit 1
fi
export AGY_CLI_DISABLE_AUTO_UPDATE=1
exec /opt/holon-acp-nightly/antigravity "$@"
