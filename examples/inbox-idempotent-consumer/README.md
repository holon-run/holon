# Idempotent Holon inbox consumer

This offline example uses Python 3.8+ and its standard-library `sqlite3`
(SQLite 3.24+). It handles one inbox delivery from stdin. Inserting a row into
`effects` stands in for a business write, not a second inbox log.

From this directory, run the acceptance tests:

```sh
python3 test_acceptance.py -v
```

Or try the same local fixture twice (first `applied`, then `duplicate`):

```sh
(
  demo=$(mktemp -d) || exit 1
  trap 'rm -rf "$demo"' EXIT

  cat >"$demo/entry.json" <<'JSON'
{
  "metadata": {
    "owner_agent_id": "orders",
    "binding_id": "verified-orders",
    "binding_generation": 1,
    "entry": {"entry_id": "entry-1"},
    "operation_key": "v1:orders:demo:store-1:order:42:created:1"
  },
  "payload": {"payload_json": {"order_id": 42}}
}
JSON

  for attempt in 1 2; do
    python3 consume.py --db "$demo/consumer.sqlite" \
      --consumer order-worker --action record-order --owner-agent orders \
      --trusted-binding verified-orders 1 --verified-inbox-input \
      <"$demo/entry.json" || exit 1
  done
)
```

## Trust and key scope

- Use the **entry detail** from an authenticated, authorized Holon inbox read
  (the JSON shape of `holon inbox read <entry_id>`), not a whole page or a raw
  webhook. `--verified-inbox-input` is a local assertion by that trusted reader,
  **not** JSON authentication. Never let a sender choose that flag or the
  consumer configuration.
- Configure the expected Holon owner and the binding ID/generation whose
  server-side mapping is allowed to supply a business key for this action.
  Supply a key only from the verified mapping's `metadata.operation_key`
  (called `operationKey` in business terms). Never copy a key or a trust flag
  from the payload, provenance, provider delivery ID, or entry ID. Keyed
  entries without a matching trusted binding are rejected without an effect.
- The stored key is exactly `(consumer_scope, action, operation_key)`. Give
  workers that should suppress each other's effects identical scope and action
  settings and the same durable database. Different scopes or actions process
  the key independently. If multiple trusted sources feed one scope and action,
  their key values must already share the same business namespace. With a
  missing or null key, every delivery runs; there is no fallback deduplication
  by inbox entry or payload. Holon validates plugin keys before writing this
  metadata, so an invalid plugin key is also absent at this boundary.

## Commit and acknowledgement

The consumer attempts to insert the unique key **inside** the transaction and
executes the business write only if it wins the insert. It never checks for the
key and then acts outside the transaction. SQLite commits the key and effect
together; the command emits a success receipt only after the transaction
completes.

| What happens | How to handle it |
| --- | --- |
| Failure before commit (`--fail-before-commit` demonstrates this) | Both writes roll back. Do not acknowledge; retry the delivery. |
| Commit succeeds but the process exits before reporting success, or ack is lost | Retry with the same scope, action, and business key. The committed key suppresses another effect. Without a business key, a retry can cause another effect. |
| `applied` or `duplicate` receipt | The caller may acknowledge the **current delivery's** returned `entry_id`. Do not ack first; don't ack an unprocessed range. This program never sends an ack or makes a network call. |

This guarantee is limited to writes that share the same durable transaction,
while the key record is retained. A local SQLite claim cannot make a remote
HTTP request, payment, or email atomic: calling first can repeat it after a
crash, while committing a claim first can lose the effect. Use downstream
idempotency with a stable key; a transactional outbox can persist the intent
atomically, but its dispatcher still needs remote deduplication or
reconciliation to handle uncertain outcomes.
