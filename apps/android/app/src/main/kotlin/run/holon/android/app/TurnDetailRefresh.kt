package run.holon.android.app

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.longOrNull
import run.holon.android.sdk.HolonConversationActivity
import run.holon.android.sdk.HolonConversationDetail

/** Main-thread single flight for the open turn. Stream commits cannot postpone or cancel its read. */
internal class TurnDetailRefresh(private val scope: CoroutineScope) {
    private var job: Job? = null
    private var pending: (suspend () -> Unit)? = null

    fun request(immediate: Boolean = false, refresh: suspend () -> Unit) {
        if (immediate) cancel()
        pending = refresh
        if (job?.isActive == true) return
        job = scope.launch(start = CoroutineStart.LAZY) {
            var pause = if (immediate) 0L else 180L
            while (isActive && pending != null) {
                if (pause > 0) delay(pause)
                val next = pending ?: break
                pending = null
                next()
                // Coalesce checkpoints received while reading into one follow-up read.
                pause = 180L
            }
        }
        job?.start()
    }

    fun cancel() {
        job?.cancel()
        job = null
        pending = null
    }
}

/** The new cursor chain is authoritative; old rows stay visible while it catches up. */
internal data class ActivityPageRepair(
    val fresh: HolonConversationDetail,
    private val previous: List<HolonConversationActivity>,
    private val usedCursors: Set<String> = emptySet(),
    private val tail: HolonConversationDetail = fresh,
    private val newestRevision: Long = fresh.detailRevision,
    private val pendingReads: Map<String, Long> = emptyMap<String, Long>().recordPendingReads(fresh),
    private val freshnessRetries: Int = 0,
    private val chain: Any = Any(),
) {
    private val oldestFresh = fresh.activities.filter { it.eventSeq != null }.minWithOrNull(activityOrder)
    private val oldestPrevious = previous.filter { it.eventSeq != null }.minWithOrNull(activityOrder)
    val covered = !fresh.hasMore || oldestPrevious == null ||
        (oldestFresh != null && activityOrder.compare(oldestFresh, oldestPrevious) <= 0)

    val cursor: String? = fresh.nextBeforeCursor?.takeIf { !covered && it !in usedCursors }
    fun display(): HolonConversationDetail = fresh.copy(
        activities = mergeModelActivityPage(previous, fresh.activities, keepOlder = !covered),
        nextBeforeCursor = if (covered) fresh.nextBeforeCursor else cursor,
    )

    fun append(before: String, page: HolonConversationDetail): ActivityPageRepair? {
        if (before != cursor || page.eventLogEpoch != fresh.eventLogEpoch) return null
        return copy(
            fresh = fresh.copy(
                activities = mergeActivityWindows(listOf(fresh.activities, page.activities)),
                coverageKind = if (page.coverageKind == "complete") fresh.coverageKind else page.coverageKind,
                coverageReason = page.coverageReason ?: fresh.coverageReason,
                hasMore = page.hasMore,
                nextBeforeCursor = page.nextBeforeCursor,
            ),
            usedCursors = usedCursors + before,
            newestRevision = maxOf(newestRevision, page.detailRevision),
            pendingReads = pendingReads.recordPendingReads(page),
        ).recheckCoveredPendingRequests()
    }

    fun updateTail(tail: HolonConversationDetail): ActivityPageRepair {
        val freshIds = fresh.activities.mapTo(hashSetOf(), HolonConversationActivity::id)
        return if (tail.hasMore && tail.eventLogEpoch == fresh.eventLogEpoch && tail.activities.any { it.id in freshIds }) {
            copy(
                fresh = fresh.copy(activities = mergeModelActivityPage(fresh.activities, tail.activities, keepOlder = true)),
                tail = tail,
                newestRevision = maxOf(newestRevision, tail.detailRevision),
                pendingReads = pendingReads.recordPendingReads(tail),
            ).recheckCoveredPendingRequests()
        } else if (tail.eventLogEpoch == fresh.eventLogEpoch) {
            ActivityPageRepair(
                tail, display().activities,
                newestRevision = maxOf(newestRevision, tail.detailRevision),
                freshnessRetries = freshnessRetries,
            )
        } else ActivityPageRepair(tail, display().activities)
    }

    fun ownsRead(startedFrom: ActivityPageRepair, before: String): Boolean =
        chain === startedFrom.chain && cursor == before

    fun delayAfter(previous: ActivityPageRepair): Long =
        if (chain === previous.chain || freshnessRetries < 2) 180
        else 1_000L shl (freshnessRetries - 2)

    /** Coverage and request freshness are independent: a later page can observe a newer turn revision. */
    private fun recheckCoveredPendingRequests(): ActivityPageRepair {
        if (!covered || !tail.hasMore) return this
        val tailIds = tail.activities.mapTo(hashSetOf(), HolonConversationActivity::id)
        val rows = display().activities
        val stale = rows.any {
            it.isPendingModelRequest && it.id !in tailIds &&
                pendingReads[it.id]?.let { readAt -> readAt < newestRevision } == true
        }
        return if (stale) ActivityPageRepair(
            tail, rows, newestRevision = newestRevision, freshnessRetries = minOf(freshnessRetries + 1, 6),
        ) else this
    }
}

private val HolonConversationDetail.detailRevision: Long
    get() = (raw["detail_revision"] as? JsonPrimitive)?.longOrNull ?: Long.MIN_VALUE

private fun Map<String, Long>.recordPendingReads(page: HolonConversationDetail): Map<String, Long> {
    val readAt = page.detailRevision
    if (readAt == Long.MIN_VALUE || page.activities.none { it.isPendingModelRequest }) return this
    return toMutableMap().apply {
        for (row in page.activities) {
            if (row.isPendingModelRequest) {
                put(row.id, maxOf(get(row.id) ?: Long.MIN_VALUE, readAt))
            }
        }
    }
}

/** One read at a time; a superseded response cannot stop or advance the replacement chain. */
internal suspend fun repairActivityPages(
    current: () -> ActivityPageRepair?,
    load: suspend (String) -> HolonConversationDetail,
    publish: (ActivityPageRepair) -> Unit,
) {
    while (true) {
        val startedFrom = current() ?: return
        val before = startedFrom.cursor ?: return
        val read = runCatching { load(before) }
        read.exceptionOrNull()?.let { if (it is CancellationException) throw it }
        val latest = current() ?: return
        if (!latest.ownsRead(startedFrom, before)) continue
        val page = read.getOrNull() ?: return
        val advanced = latest.append(before, page) ?: return
        publish(advanced)
        if (advanced.cursor == null) return
        // Yield between pages and back off when unrelated turn commits repeatedly force a full rescan.
        delay(advanced.delayAfter(latest))
    }
}
