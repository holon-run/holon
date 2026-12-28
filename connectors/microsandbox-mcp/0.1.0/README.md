# Microsandbox MCP (0.1.0)

Local microVM sandboxes for isolated code execution and file workflows through
the Microsandbox MCP server (`microsandbox-mcp@0.8.7`) over stdio.

## What it provides

MCP tools for runtime checks, sandbox lifecycle, command execution, files,
logs, metrics, volumes, images, and snapshots, plus MCP resources such as the
runtime status, policy, schemas, and sandbox/volume/snapshot indexes. The host
starts `npx -y microsandbox-mcp@0.8.7` on demand; no long-running service is
needed beyond the microsandbox runtime.

## Requirements

- Linux with KVM (`/dev/kvm`) or macOS on Apple Silicon. Without KVM, sandbox
  boot fails even though the MCP server itself starts.
- The `msb` binary and `libkrunfw` runtime are not bundled in this package. Call
  the `runtime_check` tool to inspect availability. The `runtime_install` tool
  can install them through Microsandbox's installer; it downloads executable
  software and modifies the host, so use it only when that is intended.
- Requires `npx`/Node.js on the host. The first launch downloads
  `microsandbox-mcp@0.8.7` from npm.

## Configuration

- Config `hostPaths` (`MICROSANDBOX_MCP_HOST_PATHS`, optional): colon-separated
  host path allowlist for bind mounts, host copy, and snapshot save/load. When
  unset, the server uses its working directory.

## Notes

- This package is local-only: it does not set `MSB_BACKEND`, `MSB_PROFILE`,
  `MSB_API_URL`, or `MSB_API_KEY`, so the server stays on the local runtime and
  does not send sandbox workloads to Microsandbox Cloud.
- The server keeps its default `allowlist` host path policy and leaves
  dangerous operations disabled. Host path access is limited to the configured
  allowlist.
- Command output and file reads are capped at 1 MiB by default, and exec-style
  operations use a 120-second default timeout budget; the upstream env knobs
  can be added later as typed config fields if needed.
- The `runtime_install` tool can change host system state from inside a tool
  call; callers that do not want automatic runtime installation should treat
  it as a privileged operation.

## Source

- Upstream MCP server: <https://github.com/superradcompany/microsandbox-mcp>
  (`0.8.7`, Apache-2.0)
- Runtime: <https://github.com/microsandbox/microsandbox> (Apache-2.0)
