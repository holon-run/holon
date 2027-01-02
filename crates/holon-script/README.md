# holon-script

Bounded single-turn QuickJS Generator host and bidirectional worker IPC protocol for Holon (#6203).

## Responsibilities

- Evaluates synchronous ES module Generator programs (`export function* main(self, input)`) inside a short-lived isolated worker child process (`holon __holon-script-worker`), keeping one worker process and one live Generator instance per turn without cross-step reloads or replay.
- Exposes only inert `self.think(input)` and `self.tool(name, args)` request constructors; the parent host validates request shapes, payload/frame bounds, live permissions, and shared turn budgets before dispatching.
- Injects normal results via `next(value)` and recoverable tool/model errors via `throw(error)`, while enforcing non-catchable parent-side termination and reaping on cancellation, permission denial/revocation, budget exhaustion, timeouts, crashes, and uncertain write outcomes.
- Validates candidate program versions in an isolated worker before atomic in-memory activation so invalid candidates preserve the previous version and in-flight turns remain pinned to their starting version.

## Isolation Scope

Process separation (`env_clear()`, `FD_CLOEXEC` hygiene on non-stdio descriptors, `PR_SET_PDEATHSIG` on Linux, QuickJS heap/stack/interrupt ceilings, and host `SIGKILL` watchdogs) provides fault containment for authorized programs—**not** a multi-tenant kernel security sandbox. Notice that QuickJS heap caps bound JS allocations only, not total OS process RSS.
