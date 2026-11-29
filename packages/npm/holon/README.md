# @holon-run/holon

Holon is a headless, event-driven runtime for long-lived agents. This npm
meta package installs the `holon` CLI for the current platform without any
install-time scripts or downloads: the binary arrives in a platform package
that npm selects through `optionalDependencies`.

## Install

```sh
npm i -g @holon-run/holon
holon --version
```

Or run it once without a global install:

```sh
npx @holon-run/holon --version
```

Node.js 18 or newer is required to run the launcher.

## Supported platforms

| Platform | Platform package |
| --- | --- |
| macOS (Apple Silicon) | `@holon-run/holon-darwin-arm64` |
| macOS (Intel) | `@holon-run/holon-darwin-x64` |
| Linux x64 (glibc, Ubuntu 22.04+) | `@holon-run/holon-linux-x64-gnu` |

Linux arm64 and musl (Alpine) builds are not published yet, and Windows is
not supported. On an unsupported platform the launcher prints this matrix
and exits with a non-zero status instead of installing partial files.

## How it works

- The launcher (`bin/holon.js`) resolves the platform package for
  `process.platform`/`process.arch`, spawns the real binary, and passes
  argv, stdio, exit codes, and signals through unchanged, so `Ctrl-C`,
  pipelines, and exit codes behave exactly like the directly downloaded
  binary.
- The launcher sets `HOLON_NPM_INSTALL=1` in the child environment. Runtime
  upgrade tooling uses this marker to recognize npm-managed installs and
  must direct upgrades to `npm i -g @holon-run/holon@latest` instead of
  replacing a binary that npm owns.
- Platform package versions always equal the runtime release version, and
  the meta package pins them exactly.

## License

Apache-2.0. See the
[repository](https://github.com/holon-run/holon) for source and license
text.
