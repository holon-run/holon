# @holon-run/holon-linux-x64-gnu

Platform binary package for the Holon runtime CLI (Linux x64, glibc 2.35+,
Ubuntu 22.04 or newer; musl/Alpine is not supported yet).
Install the meta package `@holon-run/holon` instead; npm selects this
package automatically on matching platforms.

Contents: `bin/holon` (the real runtime binary) and the bundled
`agent_templates/github-solver` template. Apache-2.0.
