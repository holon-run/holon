package run.holon.android.app

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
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
        )
    }

    fun updateTail(tail: HolonConversationDetail): ActivityPageRepair {
        val freshIds = fresh.activities.mapTo(hashSetOf(), HolonConversationActivity::id)
        return if (tail.hasMore && tail.eventLogEpoch == fresh.eventLogEpoch && tail.activities.any { it.id in freshIds }) {
            copy(fresh = fresh.copy(
                activities = mergeModelActivityPage(fresh.activities, tail.activities, keepOlder = true),
            ))
        } else ActivityPageRepair(tail, display().activities)
    }
}
