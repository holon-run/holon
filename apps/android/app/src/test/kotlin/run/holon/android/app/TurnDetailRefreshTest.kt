package run.holon.android.app

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest

@OptIn(ExperimentalCoroutinesApi::class)
class TurnDetailRefreshTest {
    @Test
    fun `continuous checkpoints do not postpone or cancel an open turn read`() = runTest {
        val refresh = TurnDetailRefresh(this)
        val release = CompletableDeferred<Unit>()
        val reads = mutableListOf<Int>()
        fun checkpoint(revision: Int) = refresh.request {
            reads.add(revision)
            if (revision == 2) release.await()
        }

        checkpoint(1)
        advanceTimeBy(100)
        checkpoint(2)
        advanceTimeBy(100)
        checkpoint(3)
        checkpoint(4)
        assertEquals(listOf(2), reads)

        advanceTimeBy(500)
        assertEquals(listOf(2), reads)
        release.complete(Unit)
        runCurrent()
        advanceTimeBy(180)
        runCurrent()
        assertEquals(listOf(2, 4), reads)
    }

    @Test
    fun `closing a turn drops both its pending and in flight reads`() = runTest {
        val refresh = TurnDetailRefresh(this)
        val release = CompletableDeferred<Unit>()
        val reads = mutableListOf<String>()
        refresh.request(immediate = true) {
            release.await()
            reads.add("closed")
        }
        runCurrent()
        refresh.request { reads.add("pending") }
        refresh.cancel()
        refresh.request(immediate = true) { reads.add("opened") }
        release.complete(Unit)
        runCurrent()
        assertEquals(listOf("opened"), reads)
    }
}
