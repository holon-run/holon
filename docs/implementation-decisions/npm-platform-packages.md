# npm distribution: meta package plus platform binary packages

## Choice

Distribute the `holon` CLI on npm as a meta package (`@holon-run/holon`)
whose `optionalDependencies` select exactly one platform binary package
(`@holon-run/holon-darwin-arm64`, `@holon-run/holon-darwin-x64`,
`@holon-run/holon-linux-x64-gnu`). Platform packages contain the release
binary itself plus the bundled `agent_templates/github-solver`; there is no
`postinstall` and no install-time download.

## Reason

- npm installs work offline, in CI, and through mirrors (npmmirror syncs
  the public registry); registry integrity replaces a download step.
- Skipping install scripts avoids script-security review friction and a
  second place where release bytes could diverge: the platform packages
  are materialized from the same tarballs the GitHub Release publishes.
- The meta package stays under 1MB, so `npx @holon-run/holon` only pays
  the real download for the matching platform.

## Preserved boundaries

- The bin launcher (`packages/npm/holon/bin/holon.js`) passes argv, stdio,
  exit codes, and signals through unchanged, so an npm-installed `holon`
  behaves exactly like the directly downloaded binary. On unsupported
  platforms it prints the support matrix and exits non-zero instead of
  partially installing.
- The launcher sets `HOLON_NPM_INSTALL=1` in the child environment. Upgrade
  tooling must treat this as an npm-owned install: direct upgrades to
  `npm i -g @holon-run/holon@latest` and never rewrite the binary under
  `node_modules` itself. `holon upgrade` does not exist today; the marker
  is the reserved contract for when it is implemented.
- npm package versions are stamped from the release tag in the workflow
  after the tag is validated against `Cargo.toml`; the in-repo
  `packages/npm/**/package.json` versions are development defaults and
  never gate a release.
- Stable tags publish at `latest`; beta tags never publish npm. The npm
  job is a sibling of the GitHub Release job so neither channel can block
  the other, and already-published versions are skipped on re-runs.
- `linux-arm64` and musl builds are not published in the first release;
  the platform matrix is explicit in the launcher, the package READMEs,
  and the release workflow allowlist.
