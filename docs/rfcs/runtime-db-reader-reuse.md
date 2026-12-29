# Bounded RuntimeDb reader reuse

Status: stage 1 merged in #3662; the remaining-read P0/P1 implementation was
approved on 2026-10-21. The explicit pool-level connection-creation retry
contract below remains unchanged. No production rollout authorization.

## Current structure and scope

The reader pools, writer queue, SQLite connection protection, and schema
migration engine live in `holon-storage`. The runtime database facade owns
read and write transaction composition, runtime upgrade qualifications, and
publication after commit.

`RuntimeDbWriter` already reuses its dedicated connection and serializes writes.
The batched agent-list projection collects all roster facts in one deferred
read transaction and now reuses a bounded reader. Before P1, most other
repositories still used the mixed-role `RuntimeDb::connection()` API.

Stage 1 adds an independently bounded read pool and migrates only the batched
list projection. P1 extends the same pool to remaining runtime pure reads;
the [method inventory and raw exceptions](../implementation-decisions/runtime-db-read-coverage.md)
record its scope. Neither phase changes SQL selection, canonical fences, poll
intervals, write ordering, schema, or the raw connection API. Query reduction
and Linux sidecar-check optimization remain separate, unimplemented work.

### P1 call-site integration

Repository methods collect owned results inside short reader closures. Shared
helpers take an existing connection rather than recursively checking out.
Multi-chunk lookups release each chunk before unrelated repository calls.
The outbox produced-watermark fallback uses its existing connection; the
acknowledged-row preflight returns its lease before the writer transaction.

Async monitor evidence and foreground task/wait reads need explicit blocking
boundaries; daemon outbox enumeration uses asynchronous reader admission.
Pool saturation must propagate before interpreting missing/consumed records.
Invocation and message monitors retain responsibility on retryable reader
failure instead of producing a terminal failure or initiating child cleanup.
After a delayed cold-construction failure, invocation monitoring checks the
original target's durable deletion fence before reporting failure. Deletion
during a capacity wait still resolves to cancellation for that same incarnation.
Activation preserves the underlying retryable error type and constructs its
runtime storage on a blocking worker. Retained-claims bootstrap loads its initial
execution-protocol snapshot through asynchronous reader admission with the same
acquisition deadline. A read failure propagates before recovery mutations or
ACKs; subsequent preparation and recovery ordering remain unchanged.
A host-owned cold-activation task retains the per-agent activation gate,
the bootstrap handoff guard, and an explicit per-agent `constructing` registry
slot through construction and registration, even when the requester is
cancelled: construction can write storage, while the global `runtimes` write
lock is held only for short synchronous pre-admission and post-construction
registration checks (revalidating open admission, active incarnation, slot,
quarantine, and retiring-process budget before starting the runtime loop) so
peer read projections never stall behind blocking storage construction, and
drain/deletion fences await any matching `constructing` slot. Temporary runtime
handoff owns a cleanup guard, so cancellation also stops the unclaimed runtime
and archives its ephemeral identity.
A delivery monitor validates identity once, then retains that identity
while observing canonical delivery evidence: a later deletion fence must produce
the recorded cancellation rather than replace it with an identity error.
Daemon identity discovery, reply reconciliation, and startup template candidate
selection collect owned snapshots on blocking workers before continuing async
work. Reconciliation settles its already-matched prefix before reporting a later
read error or missing receipt, preserving the original per-task ordering.
Template failure recording must preserve an existing catalog on read/decode
failure, releasing the read lease before its normal upsert.

P1 correctness, async saturation, independent review, and fixed-work A/B/A
verification are required before publication. The synchronous microbenchmark
alone does not validate monitor semantics or production performance. P2 is
observation only: no sidecar protection or cache change is authorized here.

## Read contract

During host startup, each recovered runtime completes its own bootstrap before
the next candidate is opened, but ordinary dispatch waits until the complete
recovery batch succeeds. This prevents already recovered agents from occupying
the reader pools while later agents still need them for construction/bootstrap.
Failure or cancellation closes that batch's dispatch gate; it cannot release
ordinary work. Waiting runtimes retire locally without recording another
owner's bootstrap failure as their business failure. Bootstrap completion remains
observable to the recovery owner,
so waiting for the batch cannot deadlock candidate recovery. Normal activation
outside startup and the existing reader capacities/deadlines retain their
contracts.

Daemon startup retains the dispatch completion through default-agent bootstrap,
listener/router initialization, and readiness publication. Recovery completion
alone does not release dispatch: otherwise recovered owners can occupy the pools
before the default agent opens. Dropping the completion on any later startup
failure closes the same batch. Daemon background workers start after release.

Owner-held preparation reads, including bootstrap metadata and identity reads,
use a reserved query-only pool, defaulting to four readers. Ordinary queries retain
their separate pool, defaulting to sixteen readers: observer saturation must not fail cold runtime
construction before its asynchronous bootstrap handoff. Preparation saturation
waits for existing capacity unless an explicit read scope expires or is
cancelled; it cannot open an overflow connection or fall back to the writer.
Each preparation read keeps
one Deferred snapshot and returns owned facts before another checkout or writer
transaction. Neither pool reserves a writer ticket or borrows its connection.

Input/Scheduling reconstruction first loads existing qualification through that
pool. Only an explicit missing-qualification result permits the already-held
owner to enter the existing initialization transaction. Corruption, changed
canonical facts, retired scopes and reader admission failures propagate without
initialization. Query birth cursors are read as stored; a pure read cannot create
an empty cursor or infer completeness from its absence. First initialization
still commits its complete qualification atomically.

Receipt recovery that can write qualification uses the same writer FIFO and
connection as ordinary writes. It reserves the writer before its receipt read,
retains one Immediate transaction through preparation and commit, and executes
its callback once. BEGIN contention may wait without replaying that callback;
an uncertain COMMIT still requires original-receipt reconciliation. Owner,
group, epoch, attempt identity and publication checks remain mandatory.
Recovery rollback certainty never releases or re-prepares the original business
capsule; only that original attempt's receipt/owner protocol may resolve it.

Borrowed preparation/recovery callbacks remain on their calling thread inside
the existing Tokio blocking boundary. This preserves thread-local material and
mutation witnesses while allowing other async work to progress. It is not an
enqueue-only acknowledgement or a second detached recovery worker.

Clones of a RuntimeDb share both lazily used reader pools. Neither role imposes an implicit acquisition
deadline: a valid internal admission must not fail merely because a different
agent holds a reader longer than 250 ms. Explicit scoped deadlines and
cancellation still bound request reads, including pool and blocking-queue waits.
Waiting checkouts recheck scope and protection periodically without rerunning
the business closure; the check interval is not an acquisition limit.
Cleanup and sidecar protection apply to both roles.
These bounds are not a claim of optimal sizing. Independently opened RuntimeDb
handles and raw maintenance connections are separate owners and must not be
counted as part of the same pool limit. There is no overflow connection or
fallback to unbounded raw opens.

### Configurable reader limits

`runtime.db_readers.ordinary_max_connections` (default 16) and
`runtime.db_readers.preparation_max_connections` (default 8; falls back to the
legacy default of 4 when omitted alongside `ordinary_max_connections` in
`57..=60` so pre-upgrade persisted configurations remain within 64, while
explicit sums above 64 are rejected) set the Host's two reader limits. Both must
be positive integers and their sum must not exceed
64. Validation applies to configuration loading, CLI/API set and unset, including
defaults restored by unset. Independently opened/offline RuntimeDb owners use
their own limits, so 64 is not a process-wide SQLite connection cap.

An API batch stages both fields and validates their final effective pair before
persisting any configuration. Valid updates and resets do not depend on entry
order, even when an intermediate pair would exceed 64. Malformed individual
values and invalid final pairs reject the whole batch. Single-key CLI set/unset
still validates immediately.

The Host resolves these limits once at construction. Configuration updates are
persisted for the next daemon start; a model/config reload preserves the running
Host's effective reader limits. Replacing live pools could leave old clones and
leases using the previous capacity while new pools open more connections.

Each limit controls r2d2 physical connections (including pending creation), async
admission and diagnostic holder slots together. Existing lazy growth creates a
connection only when idle capacity cannot serve demand. Healthy idle connections
remain available for reuse; there is no automatic shrink or eager preallocation.
Startup logs record both limits. More readers can reduce capacity waits across
Agents, but also allow more concurrent SQL, page caches and file descriptors.
The defaults are a bounded increase from 4/1, not a measured optimal size.

Pool waiting retains the existing cancellation, scope and protection checks.
No turn pause state or cross-daemon same-turn continuation is introduced. Writer
serialization and receipt-based recovery remain unchanged. Genuine SQLite busy
errors remain distinct from capacity waits; increasing readers does not make
writes concurrent or fix slow SQL.

Acquisition timeouts log the reader role, wait stage, waiting call site and
active leases with their call sites and elapsed time. Operator execution context
preparation can retry a checkout that never ran, within its existing three
attempt limit and after releasing the previous reservation. Terminal read
preparation and readback also retry the individual read on checkout pressure.
A settlement can retry after readback proves it did not commit. A checkout
failure that escapes operator processing preserves the original queue claim for
reconciliation. Bootstrap reads only Dequeued rows and their exact Turn
addresses. Legacy deletion maintenance can look up single-agent receipts by
indexed scope and checks multi-scope receipt ownership through the existing
JSON proof.

Internal closure APIs return owned values, never a lease, transaction, or cursor.
The synchronous API is for synchronous/blocking boundaries. The async API waits
for bounded, cancellable admission before `spawn_blocking`. An explicit read
deadline also covers unstarted blocking-queue work, which returns a retryable
error
without running its read closure after expiration. The started closure
retains admission and its connection until it actually finishes, even if its
awaiting caller is cancelled. Checkout budget does not bound SQLite execution
or change the writer's busy timeout. Recursive checkout, awaiting with a lease,
or writing while holding a read transaction is prohibited.

Read scopes use the real monotonic clock. Async admission translates the
remaining allowance, when present, once to the executor's clock and shares that
deadline between permit acquisition and blocking-queue admission; a shifted executor
clock must not reinterpret an absolute real-clock timestamp as already expired.

Readers use the established opener and protection checks, followed by
`query_only=ON`. This is an application contract, not an OS read-only boundary.
Persistent WAL configuration occurs at physical open, not on every checkout.
No SQLite shared-cache or global mutex setting is changed.

Each list operation owns one deferred transaction, ended before returning the
connection. An idle connection has no read snapshot, so subsequent requests
observe new commits and idle reuse does not pin WAL checkpoints.

## Failure and lifecycle boundaries

Live runtime database path redirection (such as retargeting an ancestor or leaf
symlink while a RuntimeDb instance is active) is unsupported. When an instance
opens and binds its writer, it resolves the canonical database path once and
binds the writer handle, main-file `(dev, inode)` identity, Linux OFD sidecar
guard, `-wal`/`-shm` sidecar checks, and every subsequent pooled or peer reader
open (including lazy pool growth and rebuilt connections after discard)
uniformly to that single bound canonical path rather than mixing mutable path
aliases. Moving or switching the database target requires stopping the service
and restarting so the new instance resolves and binds the new canonical target.

Path binding does not replace main-database or sidecar identity verification.
Protection is checked in full before executing a read and again before accepting
its result: healthy steady-state synchronous reads perform two full checks
(before the read closure and before accepting its result), while steady-state
asynchronous reads perform three full checks (retaining the post-join check on
the caller side after `spawn_blocking` returns so sidecar divergence between
worker lease release and caller join acceptance cannot bypass atomic state).
Uncontended checkout and semaphore-admission handoffs fast-check pool state and
atomic quarantine status, while connection creation, capacity wait loops,
timeouts (including zero-budget deadlines), pre-cancelled scopes, and dirty
connection discard perform full protection checks and preserve protection-error
precedence. Each Linux OFD sidecar guard caches verified `-wal`/`-shm`
`(dev, inode)` identities for its own protection lifecycle and re-runs the full
`/proc/self/fd` scan whenever sidecar identities change or disappear. Quarantine
and sidecar identity errors retain their first-fault evidence without revival;
reuse must never accept stale-file results or repair/delete sidecars.
Connections and creation work retain the protection owner until they close.

Panic, an unfinished transaction, or a connection that cannot be proved clean
causes discard. Recoverable query errors do not automatically force reconnect.
Business closures must not change connection hooks, authorizers, attachments,
temporary schema, or connection PRAGMAs. Pool internals must not capture the
complete RuntimeDb or append sender and create an ownership cycle.

No request can outlive its owner while leaving an unowned connection behind.
The last owner stops new use; existing read/creation owners keep protection
alive through actual completion and close. No pool timer may periodically
replace healthy idle connections. Mature pool integration is preferred only
if its creation, retry, error, and final-drop behavior meets this contract;
otherwise implementation stops for review rather than relaxing protection.

## Reader-pool diagnostics

`/control/runtime/performance` exposes a `reader_pools` array; a snapshot from
before this field still deserializes as empty. Each entry has one fixed `role`
(`ordinary` or `preparation`) and belongs to `resource_scope=runtime_db`.
`/control/runtime/metrics` renders the same data with only the fixed
`resource_scope`, `role`, and histogram `le` labels; no owner, agent, path,
SQL, or business value is exported.

The daemon aggregates every RuntimeDb owner connected to the process
diagnostics adapter. Owners that are offline or never wired to the adapter are
not covered, and aggregation can hide one saturated owner: these series are a
daemon total, not a per-owner view. Existing defaults (16 ordinary, 4
preparation, 64 per owner combined) still bound each owner; 64 is not a daemon
aggregation limit.

Current lifecycle gauges are `instances`, `configured_capacity`,
`connections`, `in_use`, `idle`, and `waiting`. They fall when pools or leases
end, while `instances_created`, `instances_dropped`, `connections_opened`,
`connections_closed`, and the checkout, lease, and connect counters are
process-lifetime totals that never decrease. `idle` is derived as live
configured connections minus application lease holders; it is not an atomic
r2d2 state read, so a concurrent connect or teardown can show a transient
combination. `waiting` counts unfinished checkouts (admission, blocking
scheduling, and r2d2 wait) and excludes execution.

Timing boundaries:

- `Created` follows successful shared-pool construction and `Dropped` follows
  destruction of the last facade. In-flight creation or leases may outlive the
  facade briefly, so `instances` can reach zero while `connections` stays
  positive.
- `ConnectionOpened` is recorded when a new pooled SQLite connection has been
  created and configured for reader use; `ConnectionClosed` follows the actual
  SQLite close.
- `CheckoutStarted` covers public sync/async read entry points and fixture
  warmup, which acquires the full capacity. `CheckoutFinished` records success,
  timeout, cancellation, or failure with the elapsed wait. Warmup finishes only
  after the full loop; an async caller dropping does not finish a checkout
  still owned by a running blocking worker. r2d2's internal creation polling is
  not reported as a logical timeout. An exhausted scope deadline is classified
  as timeout, including during blocking admission, even if its cancellation
  token is also cancelled.
- `LeaseStarted`/`LeaseFinished` span acquisition through connection return or
  close, including application decoding and cleanup (and fixture warmup
  holders), so lease duration is not pure SQL time.
- `ConnectStarted`/`ConnectFinished` count every `manager.connect` attempt; the
  attempt count and the failure count are separate series.

Durations use the shared fixed millisecond bounds. The snapshot exposes
count, total_ns, max_ns, and cumulative bucket counts whose last bucket is
`+Inf`. Count is derived from that same bucket sample; total and maximum are
independently sampled atomics, not a transactionally consistent snapshot.
OpenMetrics renders cumulative histograms with `le` seconds, a seconds
sum, and a count; no average or quantile is derived from the buckets. Failure
kinds use separate fixed series instead of free-form labels.

## Verification and comparison

`cargo bench --bench runtime_db` includes
`HOLON_BENCH_FILTER=projection.agent_list.reader_reuse`. It creates isolated
synthetic databases, uses 1/60 agents and 1/4/16 workers, and runs equal read work
with either no writes or a fixed burst of dedicated-writer transactions.
`HOLON_BENCH_READER_OPERATIONS` controls operations per case (default 256,
divisible by 16); `HOLON_BENCH_SAMPLES` controls repeated cases.

The same benchmark source must run on a fixed pre-pool revision containing
#3649 and on the implementation. Preserve raw samples, build/fixture identity,
CPU user/system work, read and writer latency quantiles, physical-open counter
deltas, descriptors, RSS, and WAL snapshots. Fixture first-read timing includes
lazy initialization but is not a cold filesystem-cache experiment. Repeat A/B/A
to assess host noise; do not add overhead from unrelated builds to measured runs.

Structural acceptance requires bounded physical opens under healthy warm
reuse, independent of request count. Correctness gates cover exhaustion,
cancellation before and after start, panic/error return, short transactions,
concurrent committed views, protection loss, and final owner teardown. Existing
list field/filter/degradation semantics and writer/task/wait fences must remain.
Capacity one tests lock-order and nested-acquisition risks.

Synthetic results validate a mechanism, not live CPU attribution or elimination
of snapshot failures. Reader pool and query-reduction benefits must be measured
separately. No production database or service is stressed by this benchmark.
Rollback removes the reader integration without reverting the earlier batched
list fix; no data migration or WAL deletion is needed.

### Phase 1 list benchmark (2026-10-21)

The fixed pre-pool revision is `ee283cfd5990a570700c341d2f36c045d55e9e27`.
The unchanged benchmark source ran five repetitions of all 12
agents/workers/writer combinations on each side: 15,360 reads and 1,920 writes
per artifact. Against both pre- and post-implementation controls, pooled
process CPU fell 71.2–99.5% and read p95 fell 62.6–97.4%. Healthy warm reads
opened zero new physical connections, versus 15,360 in each control.

All groups met the predeclared CPU and latency gates. Writer p95 increased by
up to 0.044495ms; some relative ratios exceeded 110%, but remained inside the
predeclared absolute +1ms tolerance for sub-millisecond baselines. This is not
evidence that writer latency is unchanged. Control CPU medians drifted from
-15.8% to +13.8%; even comparing pooled maximum CPU with control minimum CPU
within each group gave a worst ratio of 34.0%.

Pool capacity was fixed at four; this does not establish the optimal capacity.
The controls bracket the experiment but the earlier control preceded intervening
builds/tests by about an hour. Measurements exclude concurrent builds and do
not establish cold-cache, HTTP, production, memory, or long-term WAL benefits.
Raw samples, source/binary hashes, resource snapshots, and both controls are
retained in the local comparison artifacts.

The unchanged `performance_attribution` benchmark also ran 15 cases and 600
operations per side. Fixture counts, wait linkage, raw percentile recomputation,
worker/operation identities, stable per-case FD counts, and attribution
count/row deltas passed validation. Its unmigrated legacy connection and
work-queue paths still opened 40 and 240 connections per 40-operation case,
respectively. These are scope/counter controls, not evidence of pool benefits:
their fixed-order, small-sample timing differences are not causal conclusions.

## Approved connection-creation retry contract (2026-10-21)

The synchronous adapter is r2d2 0.8.10 with a local rusqlite manager, not an
adapter that introduces another rusqlite/SQLite dependency. Failed physical
connection creation may retry at pool scope, independently of the request's
checkout timeout. Existing plus pending connections remain bounded by pool
capacity. This never retries business SQL, repairs data, or bypasses protection.

Set the pool's connection timeout separately from each request's explicit checkout
budget: r2d2 also uses half that pool timeout as its creation-backoff ceiling.
Keep the pool timeout at 30 seconds, with no minimum idle reserve, no idle
timeout, no maximum lifetime, and no checkout schema probe. These settings
avoid periodic churn but do not disable failed-creation retries; r2d2 exposes
no separate retry-count or backoff switch. Creation attempts/failures and
checkout timeouts must be observable, with rate-limited failure logging.

Creation work and physical connections must retain the protection owner even
after the last public RuntimeDb clone is dropped. That owner must not retain
the append sender or the pool. In-flight creation is not forcibly cancellable;
queued retry work must not keep a dead pool alive. Tests must establish the
actual connection-close/guard-release order, including persistent creation
failure, quarantine, and teardown concurrent with creation.

Source: [r2d2 0.8.10 connection creation](https://raw.githubusercontent.com/sfackler/r2d2/v0.8.10/src/lib.rs).

The operator explicitly approved this revised retry boundary at 13:14 UTC.
Unbounded overflow, a custom general-purpose pool scheduler, and production
deployment remain outside scope.
