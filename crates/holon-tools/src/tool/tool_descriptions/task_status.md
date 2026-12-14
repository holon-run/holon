Read a specific task lifecycle snapshot by id.

For `new_subagent` / supervised child tasks, `initial_input_delivery` reports the
same structured first-input commit judgment (`not_committed`, `committed`, or
`unknown`) and identity state (`not_created`, `created`, or `unconfirmed`) used in
failure receipts, based on durable commit evidence for the original parent task,
child identity, and incarnation (never inferred from current queue depth or turn
count). A failed `TaskStatus` query itself must never be treated as
`not_committed`.
