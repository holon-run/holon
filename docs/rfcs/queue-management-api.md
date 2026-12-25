---
title: RFC: Pending Queue Message Management API
date: 2026-12-24
status: implemented
---

# RFC: Pending Queue Message Management API

Operators could see a pending count per agent but could not answer three
questions: what is queued, why it has not executed yet, and what can be done
about it now. The dispositions and dead-letter views cover settled history;
`withdraw` covers only unclaimed operator input. This RFC specifies one
unified Queue HTTP API and CLI surface (issue #5859) that answers all three
questions without resending messages or editing the database by hand.

## 1. Surface

All HTTP paths are relative to `/api/agents/{agent_id}/queue`; the CLI is
`holon queue <command> --agent <agent_id>` with JSON output support. `{id}`
is the original `message_id`.

| HTTP | CLI | Purpose |
| --- | --- | --- |
| `GET /messages` | `messages` | Dispatch-ordered pending entries, metadata only; filters by priority, origin kind, and creation time; offset pagination. |
| `GET /messages/{id}` | `inspect <id>` | Diagnostics: barriers, dispatch-order hint, position, injection request state, available actions. |
| `POST /messages/{id}/promote` | `promote <id>` | Move a normal/background entry to the head of the `next` class. |
| `POST /messages/{id}/inject` | `inject <id>` | Request delivery at the next safe point of the current turn. |
| `POST /messages/{id}/discard` | `discard <id> --reason <reason> [--confirm]` | Drop or withdraw one unclaimed entry. |

Reads are diagnostics and never mutate scheduler state. Views never decode
or return message bodies; audit events stay body-free.

## 2. Read model

`list` and `inspect` project `queue_entries` joined with the message payload
metadata and `queue_dispatch_order`. Ordering follows the dispatch order
(priority class rank, then dispatch-order hint `message_seq`, then
`created_at`). `position_in_priority` is the zero-based rank inside the
entry's own priority class; the `inspect` view computes it with the same
rule. `waiting_ms` is computed at read time.

`inspect` distinguishes the current judgment (entry status, barriers,
available actions) from durable facts (dispatch-order hint, injection
request state). Insufficient evidence is surfaced as notes, never guessed.

## 3. Promote

`promote` rewrites the dispatch-order hint so the entry becomes the head of
the `next` class; the change is durable and survives restart. It never
lowers `interject` entries (`interject_not_promotable`). Promoting an entry
that is already the `next` head is idempotent and reports `at_head` so a
caller can still request re-evaluation; promotion never claims admission
(`still_pending` stays true) and never interrupts a running turn. On commit
the runtime nudges scheduling reconciliation for an idle agent.

## 4. Inject

`inject` records a durable request (`queue_injection_requests`) that the
message be received at the next safe point of the currently open turn. It is
an ordering hint for live input attachment only; admission rules are
unchanged. Injection is rejected with a stable code when there is no open
turn (`no_active_turn`), the expected turn changed (`turn_changed`), the
entry is not injectable (interject priority, task result, timer wake, or
operator barrier: `not_injectable`), or the entry is no longer queued.
Injection never retargets a request to a different turn and never consumes
the message by itself; queue admission consumes the request exactly once.

## 5. Discard

`discard` requires a non-empty `reason` recorded in the audit trail.

- Operator-submitted input keeps the original withdrawal contract: the
  action routes through input withdrawal, needs `confirm=true`, competes
  atomically with claim/admission, deletes the body, and leaves a body-free
  terminal marker with idempotent retries (`confirm_required`,
  `already_claimed`).
- Other unclaimed entries transition to a terminal `dropped` state; the
  message body is retained for audit while the entry can never be admitted
  again.
- Barrier entries are rejected, never silently lost: timer wakes
  (`timer_wake`) must be cancelled at the timer, task-result rejoin
  (`task_result_barrier`) must be resolved through the task, and
  recovery-owned entries (`recovery_barrier`) are untouched by this API.

## 6. Withdraw replacement

The legacy `POST /messages/{message_id}/withdraw` route remains as a
compatibility entry during the migration window: same scope (unclaimed
operator input only), same events and response, backed by the same
transaction as queue discard. The conversation SDK migrates `withdrawMessage`
onto queue discard with `confirm=true`. The legacy route and SDK wrapper are
removed once callers have migrated; until then the old route cannot withdraw
non-user messages and the new route cannot bypass the withdrawal guarantees.

## 7. Non-goals

No `retry` (a pending message may never have executed; failed-task retry is
separate), no batch clear, no dead-letter replay, no scheduler rewrite, and
no message resending. Operations never raise a message's authority class.

## 8. Trust and audit

All routes require control-plane authorization. Write actions append
body-free audit events (`queue_message_promoted`, `queue_message_inject_requested`,
`queue_message_discarded`) through the existing append-only audit path;
repeated requests are idempotent and do not duplicate effects.
