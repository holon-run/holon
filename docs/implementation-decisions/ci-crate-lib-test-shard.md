# Independent Rust tests have one CI owner

The `crates` Rust Test job runs one locked `cargo test` per selected manifest.
It covers library tests, integration targets and doctests with a shared root
`target/` directory. Failures are reported after trying the remaining packages.
`holon-domain` enables `error-sanitization` and `decision-local-onnx` uses its
default features. The root build separately checks the `local-onnx` feature.

The [dependency selector](ci-rust-dependency-selection.md) supplies the PR
selection. A change confined to an independent crate's tests runs the
`crates` shard alone within the Rust Test matrix. A root-only change can
omit that shard. Standalone-only pushes check selected packages in Rust build. Shared inputs,
missing comparisons, scheduled sweeps and manual sweeps use all independent
packages. A missing or null selection means all, an empty array means none,
and an unknown name fails the job.

The shard discovers `crates/*/Cargo.toml` because the packages have their own
manifests and lockfiles outside a Cargo workspace. Its coverage check still
requires a library target and excludes only `holon-runtime`, whose tests
belong to the memory-bounded `lib-a` and `lib-b` jobs. New manifests select all packages. Runtime test tiers are decided separately.

Previously the `crates` shard ran every independent library while Rust build
also tested selected packages in separate target directories. That compiled
common dependencies repeatedly and duplicated library execution. Moving the
complete package command preserves the selected integration and documentation
checks without repeating unit tests.

Run the full independent suite locally with `make test-shard SHARD=crates`.
To reproduce a selected job, set `RUST_CRATE_SELECTION` to a JSON list of
package directories, for example `'["holon-domain","holon-inbox"]'`.
