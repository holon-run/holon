# Listen-first startup HTTP contract

## Choice

The serve path binds its listeners before startup recovery finishes
(#4713). While recovery runs, the listener serves a probe router with an
explicit contract:

- `/health` answers unauthenticated, reporting `ok`, `healthy: false`, and
  the structured startup block (phase name, elapsed time, progress
  counters). Phase names (`starting`, `reconciling`,
  `preparing_default_agent`, `ready`) are wire contract; integration tests
  assert them.
- `/api/control/runtime/readiness` and `/api/control/runtime/status` answer
  with control auth so `daemon status` observes a structured Starting
  runtime instead of reporting the daemon as stopped.
- Every other route answers `503` with the standard `service_unavailable`
  error envelope plus `Retry-After: 1`, instead of the router's default
  404. A 404 during the window would read as "no such route" or "no
  daemon", which is exactly how daemon detection misclassifies a starting
  daemon. 503 marks the answer as transient, so existing 503-retry
  conventions (for example `fetch_full_agent_status_with_retry`) apply
  unchanged.

The full router replaces the probe router through `StartupRouterSwap` once
recovery and default-agent preparation complete; requests captured during
the swap still answer from the probe router.

## Boundary

The probe router performs no host mutation and no agent activation, so
startup recovery keeps its never-activated Host precondition. Teaching
individual CLI commands to wait through the starting phases is follow-up
work; the 503 contract above is what makes that distinguishable from "no
daemon running".
