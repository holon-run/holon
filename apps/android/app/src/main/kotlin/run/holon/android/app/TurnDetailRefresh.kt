package run.holon.android.app

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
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

/** Follow the fresh snapshot's cursor chain until it covers the previously displayed range. */
internal suspend fun refreshPagedActivityDetail(
    tail: HolonConversationDetail,
    previous: HolonConversationDetail,
    readBefore: suspend (String) -> HolonConversationDetail?,
): HolonConversationDetail? {
    val oldestDisplayed = previous.activities.asSequence().filter { it.eventSeq != null }.minWithOrNull(activityOrder)
        ?: return null
    val windows = mutableListOf(tail.activities)
    val seen = hashSetOf<String>()
    var page = tail
    var coverage = tail
    while (page.hasMore) {
        val oldestInPage = page.activities.asSequence().filter { it.eventSeq != null }.minWithOrNull(activityOrder)
        if (oldestInPage != null && activityOrder.compare(oldestInPage, oldestDisplayed) <= 0) break
        val cursor = page.nextBeforeCursor?.takeIf(seen::add) ?: return null
        page = readBefore(cursor)?.takeIf { it.eventLogEpoch == tail.eventLogEpoch } ?: return null
        windows += page.activities
        if (page.coverageKind != "complete") coverage = page
    }
    return tail.copy(
        activities = mergeModelActivityPage(previous.activities, mergeActivityWindows(windows), keepOlder = false),
        coverageKind = coverage.coverageKind,
        coverageReason = coverage.coverageReason,
        hasMore = page.hasMore,
        nextBeforeCursor = page.nextBeforeCursor,
    )
}
