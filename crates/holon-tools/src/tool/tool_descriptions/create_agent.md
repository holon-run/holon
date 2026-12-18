Create an independent, persistent, self-owned agent identity. `agent_id` is required and must be stable. `name`, `template`, `initial_message`, and `model` are optional. The initial message is bootstrap input only: it is delivered only when a new identity is created, does not create a result-bearing task, and is never sent by a duplicate create. Caller provenance, authority, lineage, supervision, durability, and lifecycle attachment are bound by the runtime and are not request fields.

Optional `execution_driver` overrides the template's `[execution]` (default: native).
Use `{"kind":"native"}` or `{"kind":"acp","harness_profile":"antigravity","role":"reviewer","model":"harness-model-x"}`.
Only `kind` is required. The other driver fields are ACP-only. For ACP, including
via a template, omit the top-level provider `model`; use `execution_driver.model`
or `/acp-model`. Duplicate creation does not change the driver or model.
`agy` is the common name of the built-in `antigravity` harness profile (Holon runs
`agy acp`); do not start the `agy` CLI yourself. An ACP `model` is a harness-defined
session model ID that the harness validates: a rejected ID fails the turn without
fallback. See `holon docs agents`.
