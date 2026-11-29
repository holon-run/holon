package run.holon.android.app

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Coalesces a burst of live roster hints into at most one refresh per window.
 *
 * `/api/events/stream` emits one `agent_roster_hint` per runtime event, so a busy
 * runtime can produce dozens of hints per second. Each hint would otherwise drive
 * a full `/api/agents/snapshot` read. This throttles by window: hints that arrive
 * while a window is open only mark the roster dirty, and a trailing window runs
 * once more after the last hint so the UI converges shortly after activity stops.
 *
 * Distinct from debounce: a steady hint stream still refreshes at the window
 * cadence instead of indefinitely postponing every refresh.
 */
internal class RosterHintThrottle(
    private val scope: CoroutineScope,
    private val windowMillis: Long,
    private val isCurrent: () -> Boolean,
    private val refresh: () -> Unit,
) {
    private var windowJob: Job? = null
    private var dirty = false

    /** A new stream connection always refreshes once so the roster is current. */
    fun onConnected() {
        if (!isCurrent()) return
        dirty = false
        refresh()
        scheduleWindow()
    }

    /** A hint marks the roster dirty; the first hint of an idle period starts a window. */
    fun onHint() {
        if (!isCurrent()) return
        dirty = true
        if (windowJob?.isActive != true) scheduleWindow()
    }

    private fun scheduleWindow() {
        windowJob?.cancel()
        windowJob =
            scope.launch {
                delay(windowMillis)
                if (!isCurrent()) return@launch
                if (dirty) {
                    dirty = false
                    refresh()
                    // Keep throttling a sustained burst; the last hint leaves dirty=false
                    // so the trailing window stops after it fires once.
                    scheduleWindow()
                }
            }
    }

    fun stop() {
        windowJob?.cancel()
        windowJob = null
        dirty = false
    }
}

internal const val LIVE_ROSTER_REFRESH_WINDOW_MILLIS: Long = 3_000L
