# Runtime Error Taxonomy

## Status

Accepted for incremental implementation by GitHub issue #2269.

## Problem

Holon already has typed provider failures and selected typed runtime database
conflicts, but many runtime, tool, and HTTP boundaries still collapse errors
into free-form strings. That loses stable codes, retryability, safe source
context, and the IDs needed to follow a failure from an input message through a
turn, provider/tool/task work, and the final brief or failure artifact.

The runtime continues to use `anyhow::Error` as an internal propagation
container. This RFC defines one typed description extracted at boundaries; it
does not require replacing every internal result type.

## Contract

`RuntimeErrorDescriptor` contains:

- `domain`: a small stable classification, not a module name.
- `code`: the existing stable string code when one exists.
- `retryable`: whether repeating the same operation may succeed without a
  semantic input change.
- `operator_message`: a bounded, redacted summary safe for operator surfaces.
- `recovery_hint`: an optional bounded corrective action.
- `safe_context`: allowlisted scalar identifiers and status fields.
- `source_chain`: a bounded, deduplicated, redacted display chain.

Initial domains are:

`runtime`, `storage`, `policy`, `io`, `conflict`, `not_found`, `validation`,
`provider`, `tool`, `task`, `http`, and `unknown`.

Unknown errors are fail-closed: code `runtime_error`, domain `unknown`, and
`retryable=false`.

SQLite lock errors retain their primary and extended result codes. A pooled
read lock failure or a transaction failure with a confirmed rollback is
`storage/runtime_db_busy` and retryable. A raw lock failure without transaction
certainty is `storage/runtime_db_locked`, with retry disabled until its original
outcome is inspected. An indeterminate COMMIT or rollback remains
`storage/runtime_db_outcome_unknown` and takes precedence over any nested busy
error. A `SQLITE_FULL` transaction failure with a confirmed rollback is
`storage/runtime_db_full` and retryable after storage space is available. These
classifications never replay external commands or a completed business
callback.
Recovery errors report the recovery transaction's certainty; that certainty
cannot establish absence of the original business receipt or release its
frozen command descriptor.

Across foreign `std::error::Error::source` boundaries (including runtime retry
and lifecycle wrappers), transaction certainty, retryable storage markers, and
recovery markers remain readable. A successful outer rollback never replaces an
inner indeterminate COMMIT or rollback outcome.
`persistence_certainty=indeterminate` with a known commit/rollback phase is
positive evidence of uncertainty; a bare SQLite lock without transaction
certainty or a `RuntimeDbRetryableError` marker instead records
`missing_evidence=no_transaction_marker` (and at the message processing
boundary, `call_site=message_processing`) without guessing a transaction phase.
Non-lock domain conflicts and `RuntimeDbRetryableError` errors do not emit
`missing_evidence`. Recovery diagnostics identify `attempt=recovery` separately
from `attempt=original`. Only static storage labels, result codes, and outcome
facts cross into message diagnostics, never underlying SQLite or wrapper text.
Specialized tool settlement errors keep their own code and replay prohibition.

`retryable` describes the storage operation only. It is not authorization to
repeat a message, tool, or callback. See the [scheduler contract](runtime-scheduler-contract.md#message-processing-failures).

Storage failure context may include the static operation/table, transaction
phase, certainty, `sqlite_code` and `sqlite_extended_code`. It contains no SQL
parameters or payloads. Slow successful writes and failed callbacks report
writer queue wait, BEGIN wait and transaction lock duration separately. COMMIT
failures report their unknown outcome rather than retrying the callback.

`RuntimeErrorContext` contains correlation references:

- `message_id`
- `turn_id`
- `run_id`
- `work_item_id`
- `tool_execution_id`
- `task_id`
- `correlation_id`
- `causation_id`
- `provider`
- `model_ref`

These values identify existing records. They do not copy record payloads and do
not create a second tracing identity system.

## Classification order

The descriptor extractor walks the `anyhow` source chain and selects the most
specific supported typed source:

1. `RuntimeError`
2. `ToolError`
3. `ProviderTransportError`
4. `RuntimeStateTransitionConflict`
5. `RuntimeDbRetryableError`
6. `std::io::Error`
7. conservative unknown fallback

Provider attempt timelines may enrich context, but free-form timeline messages
do not create a stable code. Upstream provider codes such as
`context_length_exceeded` are stored on the typed transport error and queried
directly.

Gemini GenerateContent content refusals use `gemini_content_blocked` with
`InvalidResponse` / `FailFast`. Known refusal finish reasons take precedence
over partial text and tool calls; prompt feedback can also reject a response
without candidates. Only allowlisted reasons enter diagnostics; unknown prompt
block reasons are represented by a fixed label. These refusals do not retry or
schedule a fallback provider: changing the input requires an explicit decision,
not availability recovery. This is a runtime routing policy, not a requirement
of the Gemini protocol.

Ordinary Gemini responses with no usable text or tool call use the existing
retryable `EmptyResponse` budget, including responses with no candidates.
`MAX_TOKENS` remains eligible for the existing continuation path even with
empty content. Both failure classes preserve reported token usage. Fallback
wrapping retains the typed cause so runtime failure artifacts and the Failure
Brief can identify the provider error without weakening terminal settlement.

TaskStatus settlement distinguishes an unproven Task generation
(`task_status_generation_mismatch`), a mismatched Running status binding
(`task_status_binding_mismatch`), and canonical Task qualification drift during
persistence (`task_status_canonical_mismatch`). These are non-retryable Task
errors. The existing bounded retry for typed state transition conflicts still
applies, and unknown transaction outcomes retain priority.

## Boundary projections

### Tool

`ToolError` retains `kind`, `message`, `details`, `recovery_hint`, and
`retryable`. Additive `domain` and `source_chain` fields carry taxonomy data.
`holon::tool::tool_error_from_anyhow` preserves an existing nested `ToolError`; otherwise it
projects the shared descriptor.

Canonical tool failure output and audit events retain the structured
`ToolError`. Existing model-visible receipt fields remain compatible.

Expected lifecycle refusals use static `details.reason` values in both
receipts and `tool_execution_failed` audit events:

| Tool | `kind` | `details.reason` |
| --- | --- | --- |
| `DeleteAgent` | `agent_cleanup_blocked` | `runtime_execution_or_wake`, `unregistered_home_artifact` |
| `RemoveWorktree` | `worktree_removal_blocked` | `checkout_identity_mismatch`, `worktree_generation_mismatch`, `worktree_occupied`, `worktree_locked` |
| `RemoveWorktree` | `worktree_removal_precondition_required` | `merged_into_required`, `return_to_required` |
| `GetAgent` | `agent_deleted` | `agent_deleted` |

These are non-retryable tool errors. They do not change admission checks,
visibility, asynchronous deletion jobs, or successful cleanup dispositions.
The structured diagnostics do not include artifact paths or Git lock text.

### HTTP and local client

The HTTP error envelope retains required `ok`, `error`, and optional `code` and
`hint`. It additively exposes:

- `domain`
- `retryable`
- `context`
- `correlation`

Typed status mapping is:

| Domain | HTTP status |
| --- | --- |
| `validation` | 400 |
| `not_found` | 404 |
| `conflict` | 409 |
| `policy` | 403 |
| retryable `runtime` (e.g. `agent_reconciliation_pending`) | 503 |
| retryable `storage` / `io` | 503 |
| retryable `provider` | 503 |
| non-retryable `provider` | 502 |
| other / unknown | 500 |

Every HTTP `5xx` response emits exactly one structured `ERROR` log event in the
unified HTTP response layer (`holon::http`) and echoes a server-generated
`x-request-id` correlation header. The `5xx` log records `request_id`,
`method`, static `route` template (`MatchedPath` or `<unmatched>`), `status`,
`elapsed_ms`, `stage`, `domain`, stable `reason_code`, `retryable`,
`commit_state`, and allowlisted identity fields (`agent_id`,
`identity_incarnation`, `message_id`, `delivery_id`). Upstream handlers attach
sanitized metadata rather than emitting duplicate `ERROR` logs, and routes
without metadata fall back to static safe defaults (`stage="unknown"`,
`domain="unknown"`, `reason_code="unclassified_server_error"`,
`retryable=false`, `commit_state="unknown"`). Raw URIs, query strings, bodies,
credentials, attachment contents, and unfiltered error chains are never logged.

Request bodies rejected by JSON extraction (`extract_json`) keep the Axum
status and are classified by rejection type only, never by bare status,
elapsed time, or error text:

| Rejection | Status | Public `code`, also the `reason_code` of that 4xx | `retryable` |
| --- | --- | --- | --- |
| body over the size limit | 413 | `request_body_too_large` | `false` |
| body read failed, including timeout and disconnect | 400 | `request_body_read_failed` | omitted |
| JSON syntax error | 400 | `invalid_json` | `false` |
| JSON data type mismatch | 422 | `invalid_json` | `false` |
| required JSON media type missing | 415 | `missing_json_content_type` | `false` |
| any other rejection | unchanged | `request_body_rejected` | omitted |

An omitted `retryable` means unknown, not permission to resend; a slow `400`
alone cannot prove a disconnect. The rejection response itself carries the
classification as a response extension, and that extension adds
`stage="request_body"` and its `reason_code` to the existing ordinary `INFO` or
slow/large `WARN` response event. The `reason`, thresholds, level, event count,
`x-request-id`, and single-`ERROR` `5xx` contract are unchanged. The label never
travels with the request: a handler that swallows the rejection and answers
with its own response — a `2xx`, `5xx`, or even a 4xx with the same status — is
logged without it. Request bodies, parse details, underlying errors, raw URIs,
and credentials are never logged.

For Agent State reads, an owned projection can serve multiple requests. Only
the failure stage and category, domain and existing error contract cross that
boundary; each waiter attaches its own diagnostics (`commit_state=not_applicable`).
The stage identifies lookup, loaded or cold assembly, workspace enrichment, DTO
construction, read scope, serialization or the gate. The optional log-only
category distinguishes access, lifecycle, reconciliation, DB contention or
protection, gate, internal and unknown errors. Neither field is a wire enum.
Unclassified State failures use a fixed public message, not the source error.

Endpoint-specific existing statuses and codes remain valid. The generic
boundary mapping is used where an `anyhow::Error` reaches `error_response`.
The local client reads all new fields but continues to accept old envelopes.

Task and work-item lifecycle handlers must produce typed domain errors before
the HTTP boundary. HTTP code must not depend on `starts_with`, `ends_with`, or
`contains` over an error message.

### Failure artifacts

`FailureArtifact` retains its existing category, kind, summary, provider,
model, status, task, exit status, source chain, and metadata fields. It
additively exposes:

- `domain`
- `retryable`
- `recovery_hint`
- `context`

Provider, runtime, and task failure artifacts project the same taxonomy and
reuse the existing message, turn, run, work-item, tool, task, provider, and
model identifiers. Additive serde defaults keep old persisted JSON readable.
State bootstrap projections must bound all added strings.

## Redaction and bounds

No public descriptor may serialize raw `Debug` output, request/response bodies,
SQL, environment variables, authorization headers, bearer tokens, capability
URLs, URL credentials or queries, or arbitrary absolute paths.

The implementation:

- allowlists `safe_context` keys;
- removes URL credentials, query, and fragment;
- replaces absolute path prefixes with a redacted marker and basename;
- redacts messages containing known authorization or token markers;
- bounds each public string and the number of source-chain entries;
- deduplicates source-chain entries after redaction.

High-cardinality correlation values may appear in records, artifacts, audit
payloads, and structured logs. They must not become metric labels.

## Persistence

This contract uses additive serde fields in existing JSON records and evidence.
No SQLite schema migration is required. Existing `MessageEnvelope`,
`TurnRecord`, `ToolExecutionRecord`, `TaskRecord`, audit events, and brief
records already contain the required identifiers or adjacency.

## Compatibility

- Existing string codes remain unchanged.
- Existing required JSON fields remain unchanged.
- New fields use serde defaults and omission when empty.
- Provider retry count, fallback order, and wire behavior are unchanged.
- Old clients can ignore new fields; new clients accept old envelopes.
- Existing metadata remains readable, but taxonomy facts should not only exist
  in metadata.
- Clients that exactly match the former generic `request_body_rejected` for an
  oversized or unreadable request body must also accept
  `request_body_too_large` and `request_body_read_failed`, while keeping
  fallbacks for older servers that still emit the generic code and for unknown
  codes.

## Non-goals

- Replacing all `anyhow` usage.
- Defining a plugin or registry system for errors.
- Rewriting provider retry policy.
- Adding distributed tracing or a vendor observability backend.
- Adding high-cardinality metric labels.
- Performing the `types.rs` or storage facade refactors tracked separately.

## Verification

Tests must cover:

- typed classification through multiple `anyhow::Context` layers;
- conservative unknown retryability;
- source-chain bounds, deduplication, URL/path/secret redaction;
- ToolError compatibility and typed runtime/provider projections;
- typed task/work-item HTTP status and local client decoding;
- provider upstream code detection without message substring matching;
- runtime, provider, and task failure artifact taxonomy and correlation fields;
- state bootstrap bounds for added artifact fields.
- request-body rejection codes, `false` versus omitted `retryable`, and
  request-isolated response log labels.
