---
title: RFC: Runtime Configuration Surface
date: 2026-04-22
status: draft
issue:
  - 370
---

# RFC: Runtime Configuration Surface

## Summary

Holon should separate configuration by lifecycle and ownership.

The runtime should use three distinct layers:

- startup settings
- runtime-mutable configuration
- agent state

The core contract is:

- startup settings are supplied through environment variables and CLI flags;
  daemon serve intent may be inherited from its lifecycle-owned profile
- `config.json` stores only runtime-mutable configuration
- agent-specific overrides and behavior state belong to agent state, not to
  `config.json`

## Why

Configuration is currently too easy to interpret as one flat mutable surface.
That creates ambiguity:

- some values are only meaningful during process startup
- some values should affect future turns of a running runtime
- some values belong to one specific agent rather than the runtime as a whole

Holon should make these lifecycles explicit instead of relying on operator
guesswork.

## Lifecycle Layers

## 1. Startup Settings

Startup settings define how the process is bootstrapped.

They include values such as:

- home and data roots
- listener and socket binding
- control-plane bootstrap and authentication inputs
- other host wiring values that are only interpreted during startup

Startup settings are not part of Holon's runtime mutation surface.

### Contract

- startup settings are supplied through environment variables and CLI flags;
  daemon serve intent persists separately from runtime-mutable configuration
- startup settings are read during process startup
- Holon does not provide a config-mutation command surface for them
- changing startup settings requires restarting the affected process

## 2. Runtime-Mutable Configuration

Runtime-mutable configuration controls behavior that a running Holon host may
change without redefining process wiring.

Examples include:

- default model selection
- model fallback chain
- model metadata overrides keyed by `provider/model`
- explicit unknown-model fallback policy
- other future runtime behavior settings that naturally apply to future turns

### Contract

- runtime-mutable configuration is the only configuration class stored in
  `config.json`
- runtime-mutable configuration is the only configuration class exposed through
  runtime configuration mutation surfaces
- mutating runtime configuration affects future turns, not in-flight provider
  turns
- a running host should be able to report the currently effective runtime
  configuration

For model configuration specifically:

- built-in model metadata may be compiled into Holon from local source mirrors
- `config.json` may override runtime policy fields for known `provider/model`
  entries
- `config.json` may define one explicit fallback policy for unknown models
- the runtime should expose both the effective model ref and the resolved
  runtime policy actually in use

## 3. Agent State

Agent state is neither startup configuration nor runtime-wide configuration.

It includes agent-specific persisted values such as:

- model override
- workspace attachment state
- waiting and work state
- future agent-scoped bootstrap or role state

### Contract

- agent state is persisted under the agent's own storage
- agent state mutation uses agent control surfaces, not runtime config
- agent state may override runtime-wide defaults where the agent contract
  explicitly allows it

## `config.json`

`config.json` remains the persisted file-backed store for runtime-mutable
configuration.

It should not be used as a mixed store for:

- startup-only process wiring
- per-agent state
- operator-facing ephemeral session state

This keeps the file's meaning stable:

- it is the persisted source of truth for runtime behavior settings that a
  running Holon runtime may also expose through control APIs

## Mutation Surface

Holon should keep mutation surfaces aligned with lifecycle class:

- startup settings: env vars and CLI flags, with daemon-owned serve inheritance
- runtime-mutable config: runtime control API and matching CLI surface
- agent state: agent control API and matching CLI surface

These surfaces should not be collapsed into one generic `config` abstraction.

The daemon control API exposes this split through:

- `GET /control/runtime/config`, which returns the effective runtime
  configuration surface for the running host
- `PATCH /control/runtime/config`, which persists supported runtime-mutable
  keys to `config.json` and returns a per-key effect classification

Supported live-mutable updates return `accepted_reload_scheduled`: the durable
`config.json` write has completed and the host has accepted a reload
generation, but the request does not wait for every loaded runtime to rebuild
its provider state. Startup-only changes return `accepted_requires_restart`.
Removing an already absent persisted provider returns `accepted_no_change`
without scheduling a reload. `changed` reflects the accepted write effects, not
a persisted-value diff: setting an identical provider definition or unsetting
an absent header on an existing provider can still schedule a reload.
Unsupported keys are rejected with structured reasons instead of silently
editing files.

The persisted `runtime.db_readers` limits are a runtime resource setting whose
effect requires the next Host construction. They remain writable through this
API and the CLI, but report `accepted_requires_restart`. Reload preserves the
running limits and reader pools; it must not install a second set of pools for
new Agents while existing Agents retain the old ones. See
[reader limits](runtime-db-reader-reuse.md#configurable-reader-limits).

Runtime config and credential mutations share one host-owned reload
coordinator. The coordinator serializes reload rounds, coalesces bursts, and
runs another round when a newer generation is requested while one is already
applying. Each round reads the latest durable `config.json` and credential
store, publishes that host configuration, and then reloads the runtimes that
were loaded when the round began.

`GET /control/runtime/config` and the response to
`PATCH /control/runtime/config` expose:

- `requested_generation`
- `completed_generation`
- `state` (`idle`, `applying`, `completed`, or `failed`)
- the most recent reload error, when present

The mutation response therefore confirms durable acceptance, not completed
runtime convergence. Future turns converge asynchronously. An in-flight
provider turn continues with the snapshot it already owns. A failed generation
remains observable, and a later successful mutation schedules another attempt.

### First-run setup projection

Both runtime config responses also include `setup`:

```json
{
  "status": "blocked",
  "default_model": "openai@default/gpt-5.4",
  "provider": "openai",
  "actions": ["configure_model_credential"]
}
```

`status` is `ready` or `blocked`; model and provider are nullable strings, and
`actions` is an array of stable action IDs. This projection uses only the
host's effective configuration, not a submitted or persisted candidate.
It reuses onboarding's model-provider repair actions and the bootstrap
provider-chain construction gate, including configured fallback policy.
Deferred generic OAuth profiles are parsed locally before declaring readiness.
Supported `auth.source=none` providers and existing usable OAuth profiles do
not require an API key. Optional search, vision, image generation, unrelated
credentials, and onboarding's aggregate status do not block first-run setup.

`ready` means local runtime prerequisites are satisfied, not that credentials,
network connectivity, billing, or a model response have been verified remotely.
An applying, failed, or outstanding reload always yields `blocked` with no
configuration repair actions; clients explain that lifecycle using `reload`,
and must not interpret an empty action list as readiness.
For model blockers, only `configure_model_provider` and
`configure_model_credential` are exposed. An unknown blocker falls back to
`configure_model_provider`; raw errors, onboarding details, commands, paths,
credential material, and credential profile names are never copied into setup.
The default model/provider identify the configured primary even when a valid
fallback makes the provider chain ready.

## Status And Inspectability

Holon should make the active source of truth inspectable:

- which startup settings were used to boot the process
- which runtime configuration is currently effective
- which agent-specific overrides are active for one agent

The operator should not have to infer lifecycle class from file location or
command naming alone.

For model-aware runtime configuration, inspectability should include:

- the effective model ref
- the resolved prompt/compaction/output policy derived for that model
- whether the resolved policy came from a built-in catalog entry, a config
  override, or an explicit unknown-model fallback

## Prompt Attachment Limits

`api.prompt.attachment_max_bytes` is runtime-mutable configuration shared by
image and file attachments on the operator prompt endpoint. It defaults to
64 MiB (67,108,864 bytes) per decoded attachment. The value must be positive
and no greater than half the host's maximum `usize`, so the derived request
limit fits in the HTTP body's size type.

The total JSON request limit is `max(32 MiB, 2 * attachment_max_bytes)`,
including prompt text, Base64 data, and attachment metadata. Its default is
128 MiB. Multiple attachments must still fit within this total request budget;
the per-attachment limit does not guarantee that an arbitrary number of
maximum-sized attachments can be sent together.

Configure the limit with, for example:

```sh
holon config set api.prompt.attachment_max_bytes 67108864
```

The existing runtime configuration PATCH API also accepts this key and
schedules a live reload. Once applied, the next prompt request snapshots the
effective setting for both HTTP body extraction and decoded attachment
validation. In-flight requests keep their original snapshot. The handshake
reports the effective image, file, and total body limits from the same setting.
This does not change the separate `ViewImage` tool's input limit.

## Non-Goals

- do not define every startup flag in this RFC
- do not define the final CLI syntax for runtime-config mutation
- do not redesign agent profile or instruction-loading behavior here
- do not define general startup persistence here; daemon serve intent has the
  focused lifecycle contract in `daemon-serve-profile-persistence.md`

## Related RFCs

- `daemon-serve-profile-persistence.md`
- `agent-control-plane-model.md`
- `agent-profile-model.md`
- `instruction-loading.md`
- `execution-policy-and-virtual-execution-boundary.md`
