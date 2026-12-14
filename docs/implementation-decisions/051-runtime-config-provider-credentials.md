# Runtime Config Provider Credentials

Holon's first provider credential surface uses an owner-only
`~/.holon/credentials.json` file as the durable credential store fallback.

The provider definitions in `config.json` store only routing metadata and
credential profile ids. Raw secret material stays in the credential store and
operator-facing CLI output reports only redacted profile status.

`config credentials import/list/set/remove` require the local daemon by
default. The CLI verifies a Unix socket or loopback IP and the selected home,
and forwards declared caller provenance without using it for admission. The
daemon checks control access. `import --from gh` runs locally and uses the
same PUT as `set`; GET lists only redacted metadata. A successful write waits
for reload. A failed reload leaves the change committed but not applied;
fix the configuration before reloading. A lost write response means the
outcome is unknown: inspect status, do not automatically repeat the write.
Neither mode verifies that the upstream service accepts the credential.

**Migration:** before first startup or on a client-only machine, change
scripts to `holon config credentials --offline list` (likewise for `import`,
`set` and `remove`). This uses local permissions, the same exclusive
maintenance lease as daemon startup and the store's writer lock. It never
contacts the daemon or claims a runtime reload. Offline writes return
`applied_via: offline_store`. There is no automatic fallback. Interactive
OAuth remains local, with its existing restrictions and no `--offline`.

`config providers set` replaces one complete provider definition in a single
runtime config PATCH. This preserves the offline replacement semantics without
persisting an incomplete definition. Header edits update only the selected
provider or endpoint layer inside the same persisted-config transaction.
