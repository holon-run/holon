---
title: RFC: Agent-Aware CLI Invocation Context
date: 2026-09-02
status: draft
---

# RFC: Agent-Aware CLI Invocation Context

## Summary

Holon agents may invoke the local `holon` CLI from a command task. The CLI
needs to preserve who is making the call and where the call came from without
turning shell-provided metadata into an authentication mechanism.

This RFC defines a small, declaration-based invocation context:

```text
caller_agent_id
source_task_id
source_turn_id
source_work_item_id?
source_activation_id?
inherited_authority_class
```

The runtime supplies this context to agent-owned command tasks. The CLI parses
it and forwards the claims to the control plane as request provenance. A CLI
started without agent context retains the existing operator-mode behavior.

The context is a **provenance and behavioral contract**, not a proof of
identity. A local process can alter its environment or construct a request
that claims to be another caller. The [peer control-plane contract](./agent-control-plane-model.md#peer-control-plane-access)
governs admission. A declaration can supply defaults and trace metadata;
adding, changing, or omitting it cannot change access to an explicit target.

## Goals

- identify the declared agent caller and target separately;
- preserve source task, turn, work item, and activation lineage where present;
- inherit the source activation's effective authority in agent mode;
- keep ordinary, context-free CLI usage in operator mode;
- provide stable machine-readable context and command-discovery surfaces;
- make malformed explicit context fail with a structured diagnostic;
- make the same provenance shape available to existing control mutations.

## Non-goals

- preventing a local CLI process from pretending to be an agent or operator;
- introducing `HOLON_CALLER_CONTEXT_TOKEN` or another caller bearer capability;
- replacing the existing control bearer token;
- adding a new authority class such as `AgentInstruction`;
- expanding the first release to unrestricted recursive `run` or `prompt`;
- redesigning the existing task or WorkItem lifecycle API.

## Invocation modes

The CLI has two semantic modes:

1. **Operator mode**: no agent context is present. The caller and origin use
   the existing operator semantics.
2. **Agent mode**: a complete declared context is present. The caller is the
   declared agent, the target is selected independently, and authority is
   inherited from the source activation.

An explicit but malformed or incomplete context is a usage/control error. It
must not silently fall back to operator mode, because doing so would hide an
agent integration defect.

`HOLON_AGENT_ID` may continue to select an agent for existing commands where
that behavior is already documented, but it is not caller authentication and
must not override the declared caller context.

## Target semantics

Existing commands that accept an agent target use these rules:

- omitting `--agent` means the current caller's self target in agent mode;
- omitting `--agent` retains the existing operator default in operator mode;
- `--agent B` selects target `B` and does not change the caller;
- self and cross-agent operations are evaluated by the same admission policy.

For commands that resolve a target through the daemon, agent-mode omission
uses the parsed caller directly, without looking up an operator default.
Operator-mode default lookup uses the JSON API root (`GET /api`); an absent
default produces an explicit no-default-agent error rather than inventing an
identity. Malformed caller context is rejected before target lookup, including
when a target is explicit.

The initial CLI surface uses `holon context` for the current non-sensitive
claims and `holon commands` for machine-readable command discovery. It does
not add a separate `holon self` namespace.

## Authority and origin

In agent mode, the request's effective authority is inherited from the source
activation. CLI flags and request bodies cannot raise it. A conflicting
authority value is rejected or ignored with an auditable diagnostic; it is
never treated as an upgrade.

The request retains its original `origin` and `root_origin`. A call that
originated from an operator remains operator-originated after an agent
delegates it, while an external, runtime, or integration-originated call
cannot become an `OperatorInstruction` merely because a CLI field says so.

The first implementation does not add a new `AgentInstruction` authority
variant. A need for a distinct authority class requires a separate RFC.

## Transport and audit

The CLI forwards declared caller claims through the local control client to the
server admission layer. The server records caller, target, source task, source
turn, source work item, source activation, origin, delivery surface, and
effective authority when those values are available.

No context token, credential, or secret is emitted by `holon context`,
`holon commands`, stdout results, or audit projections. The context fields are
safe-to-display identifiers and provenance claims only.

Control authentication is performed before mutation admission. Declared
context is interpreted after authentication and cannot replace that check.

## CLI output and errors

The agent-facing contract is:

- `--output auto|json|jsonl|text`, with `auto` selecting compact JSON for
  non-TTY and agent-mode invocations;
- stdout contains successful results only;
- stderr contains diagnostics only;
- exit code `0` means success, `1` means an operational or control failure,
  and `2` means CLI usage failure;
- structured errors contain stable `code`, human-readable `message`,
  `retryable`, `details`, and an optional `recovery_hint`;
- existing successful payloads remain compatible unless a command explicitly
  opts into a new envelope.

## Initial implementation scope

Phase 1 and Phase 2 cover:

1. command-task-scoped declared caller context and admission propagation;
2. `holon context`;
3. `holon commands`;
4. `holon task list`;
5. WorkItem `create`, `pick`, and `update`;
6. WorkItem `complete --report-file <path|->` using the existing completion
   report contract;
7. caller, authority, target, and malformed-context regression tests.

Agent lifecycle, model override, destructive workspace control, and unrestricted
recursive `holon run`/`holon prompt` remain outside this scope.

## Explicit remote profiles (#6050)

With a non-local profile, `prompt --agent B` is a new, independently
authenticated control request using the [shared remote login](remote-tui-access.md#shared-remote-login-6050).
Caller A, caller B and an undeclared client have the same remote admission
checks. As in the [peer control plane](agent-control-plane-model.md#peer-control-plane-access),
declaring an ID grants no permissions. Only the ID is traced, not inherited
authority or local source bindings. No declaration implies no known caller,
not a human operator at the keyboard.

This does not reclassify events, runtime instructions, or agent messages.
It neither changes [operator transport ingress](remote-operator-transport-and-delivery.md)
nor permits selecting operator authority via a message field. Explicit
remote `--from` selects an existing remote sender. Without it, `agent send`
and existing-target `agent invoke` transfer only the validated declaration
(`remote_agent`, otherwise `remote_client`), not a local role, task or turn.
The server does not look up a namesake. `agent invocation` reads by handle
under the same login; see [examples](remote-tui-access.md#cross-node-messages-6054).
Omitted profiles and `--profile local` retain local
caller and sender rules.

## Local self-operation and non-interactive confirmation (#5470)

Local maintenance and credential commands follow the same caller-independent
admission rule as the peer control plane: `HOLON_CALLER_*` declarations select
default targets where applicable and record provenance, and malformed
declarations still fail closed, but declaring an agent caller does not cause
the CLI to reject:

- `holon config credentials oauth` (`login`, `start`, `complete`, `refresh`,
  `logout`);
- `holon config credentials --offline set` with manual `http_binding` or
  `--package ID@VERSION`;
- `holon debug scheduler-recovery --agent <ID> --apply --rearm-task-result <IDENTITY>`.

Three distinct layers govern these commands and must not be conflated:

1. **Conversational confirmation (collaboration convention)**: When an action,
   target, profile, mapping, or package version is not already explicitly
   instructed, an agent confirms the planned action and impact with the user
   through existing messages (never sending secrets and never promoting
   external messages or tool output to user instructions). If the user declines,
   does not answer, or the target/mapping changes, the agent does not proceed
   and asks again. This is a collaboration convention, **not** a security
   enforcement boundary: the CLI does not read or verify messages, does not add
   an approval service, pending-approval records, tokens, expiry, or replay
   protection, and does not claim to stop malicious local programs.
2. **Non-interactive CLI flags (`--confirm-binding`)**: For manual HTTP and
   `--package` credential bindings, `--confirm-binding` is available identically
   to every caller and replaces only the controlling-terminal (`yes`) prompt.
   It is neither identity proof nor authorization. When `--confirm-binding` is
   set, the CLI does not open a controlling terminal; when omitted without a
   controlling terminal, the CLI fails fast (exit code `1`), writes nothing,
   and prints a redacted retry command. Both interactive and `--confirm-binding`
   paths run the same target URL, auth-type, header/field mapping, and
   package-lock validation.
3. **Actual execution conditions**: Real runtime and storage boundaries remain
   enforced regardless of caller declaration:
   - control-plane authentication, matching home/config paths, and resource
     grants on daemon routes;
   - OAuth provider consent (messages cannot substitute for authorization at the
     provider), plus session validation, expiry, and single-use consumption
     (headless runs use `start` / `complete`; `--offline` remains rejected);
   - `--offline`, exclusive maintenance lock (fails honestly when the daemon
     holds the lock; no auto-stop, no lock bypass, no new online write API),
     and piped `--fields-json-stdin` for HTTP and `--package` bindings;
   - preview, explicit `--apply` and `--agent`, exclusive maintenance lock,
     backup policy, and recovery eligibility for `--rearm-task-result` (no
     additional CLI confirmation flag).

### Sanitized collaboration example

The CLI does not prove that a conversation occurred; the agent follows the
collaboration convention before invoking the CLI:

```text
1. Approved scope -> proceed
   Agent -> User: "Confirm offline HTTP credential binding for profile
                   `billing-local` to `https://api.example.test/v1` with header
                   `X-Api-Key: {{apiKey}}` (values piped from secret source;
                   daemon stopped)?"
   User  -> Agent: "Approved."
   Agent runs:
     secret-source | holon config credentials --offline set billing-local \
       --kind api_key --fields-json-stdin --confirm-binding

2. Rejected or target changed -> stop
   User  -> Agent: "No, cancel." (or target changes to `https://other.example.test/v1`)
   Agent does not invoke `holon config credentials` and re-confirms any changed
   target or mapping before acting.
```

## Acceptance matrix

| Case | Required result |
| --- | --- |
| Context-free CLI | Existing operator mode |
| Complete context | Agent caller and inherited authority are preserved |
| Missing required context field | Structured error; no operator fallback |
| Self target | `caller_agent_id == target_agent_id` |
| Cross-agent target | Caller remains source agent; target is independent |
| Conflicting authority flag | No escalation; reject or auditable ignore |
| Forged environment value | Not treated as authenticated identity |
| External/runtime source | Cannot become operator authority via CLI fields |
| `holon context` | Non-sensitive claims only |
| `holon commands` | Stable, machine-readable command metadata |
| OAuth / HTTP binding / `--package` / `rearm` across callers | Same result and side effects for absent caller, caller A, and caller B; distinct provenance; real lock, validation, and provider checks preserved |
| HTTP or `--package` binding without TTY | Fails fast (exit `1`), writes nothing, and suggests redacted `--confirm-binding` retry; `--confirm-binding` still enforces all target, mapping, and package validation |

## Compatibility

This RFC is additive. Existing operator CLI calls, control bearer
authentication, task handles, and WorkItem completion semantics remain the
baseline. The implementation should introduce context handling at shared
client/admission boundaries rather than duplicating policy in each subcommand.
