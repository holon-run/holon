# Runtime Config Provider Credentials

Holon's first provider credential surface uses an owner-only
`~/.holon/credentials.json` file as the durable credential store fallback.

The provider definitions in `config.json` store only routing metadata and
credential profile ids. Raw secret material stays in the credential store and
operator-facing CLI output reports only redacted profile status.

When the local daemon is available, `config credentials set/remove` use its
credential API. The daemon uses the same store and schedules a reload of the
running provider registry for future turns. The CLI reports the requested
generation and redacted status, not the credential values. An unavailable
daemon permits an offline write; a rejected request does not.

`config providers set` replaces one complete provider definition in a single
runtime config PATCH. This preserves the offline replacement semantics without
persisting an incomplete definition. Header edits update only the selected
provider or endpoint layer inside the same persisted-config transaction.
