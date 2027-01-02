---
title: "Web GUI: Remote access, builds, and diagnostics"
summary: Check remote access, compare builds, and inspect turn timings.
order: 175
---

# Web GUI: Remote access, builds, and diagnostics

Check which runtime the browser connects to and which build serves the page. For slow turns, compare timings across runtime stages.

Back to [Use the Web GUI](./use-web-gui.md).

## Remote Access

The Web GUI works with Holon's remote access modes. When the daemon is
configured for remote access (tunnel, tailnet, or LAN), open the GUI URL
through the same endpoint:

```text
# Example: LAN access from another machine on the same network
http://<daemon-host>:7878/
```

Configure CORS if accessing from a different origin. See
[Remote Access](/guides/connect-remote-runtime) and
[Configuration](/reference/configuration) for details.

## Embedded vs Development Build

Release binaries include the Web GUI. Start the daemon and open its browser
origin; normal use needs no Node.js installation or UI build.

For UI development, follow [Run Holon locally](../maintainers/local-runtime.md#web-gui-development).

## Performance Diagnostics

If a request is slow, first inspect the agent's wait reason and execution
details. For counters across the runtime, use the
[observability guide](configure-observability.md). The endpoint and field
definitions are in [Runtime performance snapshots](../reference/observability.md#runtime-performance-snapshots).
