package run.holon.android.app

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest

@OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)
class RosterHintThrottleTest {
    private val window = LIVE_ROSTER_REFRESH_WINDOW_MILLIS

    @Test fun `a burst of hints coalesces into one refresh per window`() = runTest {
        var refreshes = 0
        val throttle = RosterHintThrottle(this, window, isCurrent = { true }, refresh = { refreshes++ })

        // First hint of the idle period starts a window but does not refresh immediately.
        repeat(20) { throttle.onHint() }
        runCurrent()
        assertEquals(0, refreshes)

        advanceTimeBy(window)
        runCurrent()
        assertEquals(1, refreshes, "one refresh per window for a dense burst")

        // The trailing window stops once no new hint arrives.
        advanceTimeBy(window)
        runCurrent()
        assertEquals(1, refreshes)
        throttle.stop()
    }

    @Test fun `a sustained burst refreshes once per window instead of postponing forever`() = runTest {
        var refreshes = 0
        val throttle = RosterHintThrottle(this, window, isCurrent = { true }, refresh = { refreshes++ })

        // Hints arriving at a fraction of the window cadence keep the throttle ticking.
        // Over four windows of sustained hints the throttle refreshes once per window;
        // a pure debounce would never refresh while hints keep coming.
        val cadence = window / 4
        throttle.onHint()
        runCurrent()
        repeat(16) {
            advanceTimeBy(cadence)
            throttle.onHint()
            runCurrent()
        }
        // 16 hints at window/4 spacing span four windows; the first hint only opens a window.
        assertEquals(4, refreshes)
        throttle.stop()
    }

    @Test fun `onConnected always refreshes immediately`() = runTest {
        var refreshes = 0
        val throttle = RosterHintThrottle(this, window, isCurrent = { true }, refresh = { refreshes++ })

        throttle.onConnected()
        runCurrent()
        assertEquals(1, refreshes)

        // Hints right after connect are still throttled, not refreshed again immediately.
        repeat(10) { throttle.onHint() }
        runCurrent()
        assertEquals(1, refreshes)
        advanceTimeBy(window)
        runCurrent()
        assertEquals(2, refreshes)
        throttle.stop()
    }

    @Test fun `stale hints are ignored`() = runTest {
        var refreshes = 0
        var current = false
        val throttle = RosterHintThrottle(this, window, isCurrent = { current }, refresh = { refreshes++ })

        throttle.onConnected()
        repeat(5) { throttle.onHint() }
        runCurrent()
        assertEquals(0, refreshes)

        current = true
        throttle.onConnected()
        runCurrent()
        assertEquals(1, refreshes)
        throttle.stop()
    }

    @Test fun `stop cancels pending windows`() = runTest {
        var refreshes = 0
        val throttle = RosterHintThrottle(this, window, isCurrent = { true }, refresh = { refreshes++ })
        repeat(5) { throttle.onHint() }
        runCurrent()
        throttle.stop()
        advanceTimeBy(window)
        runCurrent()
        assertEquals(0, refreshes)
    }
}
