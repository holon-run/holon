package run.holon.android.app

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import run.holon.android.sdk.HolonConversationActivity
import run.holon.android.sdk.HolonConversationDetail
import run.holon.android.sdk.HolonConversationTurn

class ModelActivityPresentationTest {
    @Test fun `a request updates in place from in flight to succeeded and ignores replayed older revisions`() {
        val started = request("first", 2, 1, "in_flight")
        val finished = request("first", 2, 2, "succeeded", duration = 12)
        val initial = mergeModelActivityPage(emptyList(), listOf(started), keepOlder = false)
        assertEquals(ModelRequestPresentationStatus.InFlight, presentRequest(initial.single()).status)

        val updated = mergeModelActivityPage(initial, listOf(finished, finished), keepOlder = false)
        val replayed = mergeModelActivityPage(updated, listOf(started), keepOlder = false)
        assertEquals(listOf(finished), updated)
        assertEquals(updated, replayed)
        assertEquals(modelRowKeys(initial), modelRowKeys(updated))
        val row = presentRequest(replayed.single())
        assertEquals(ModelRequestPresentationStatus.Succeeded, row.status)
        assertEquals(12L, row.durationMillis)
        assertEquals("fixture@default/primary-model", row.route)
    }

    @Test fun `failure then route switch then success are three independent rows in canonical order`() {
        val failed = request("first", 2, 2, "failed", failure = "rate_limited")
        val switched = activity("model_switch", "route", 3, 1) {
            put("from_model_ref", "fixture@default/primary-model")
            put("to_model_ref", "fallback@default/fallback-model")
            put("reason_category", "rate_limited")
        }
        val succeeding = request("second", 4, 1, "in_flight", route = "fallback@default/fallback-model")
        val succeeded = request("second", 4, 2, "succeeded", route = "fallback@default/fallback-model")

        val before = mergeModelActivityPage(listOf(failed), listOf(switched, succeeding), keepOlder = true)
        val after = mergeModelActivityPage(before, listOf(succeeded, switched), keepOlder = true)
        val rows = turnProcessRows(turn(), after).map { assertIs<TurnProcessRow.Activity>(it).activity }
        assertEquals(listOf(failed, switched, succeeded), rows)
        val failureRow = presentRequest(rows[0])
        assertEquals(ModelRequestPresentationStatus.Failed, failureRow.status)
        assertEquals("Rate limited", UiCopy.translate(requireNotNull(failureRow.failureLabel), "en"))
        val switchRow = assertIs<ModelActivityPresentation.Switch>(modelActivityPresentation(rows[1], turnEnded = false))
        assertEquals("fixture@default/primary-model", switchRow.fromRoute)
        assertEquals("fallback@default/fallback-model", switchRow.toRoute)
        assertEquals(failureRow.failureLabel, switchRow.reasonLabel)
        assertEquals(ModelRequestPresentationStatus.Succeeded, presentRequest(rows[2]).status)
        assertEquals(listOf(TurnNotice.Running), turnNotices(turn()))
        assertEquals(
            emptyList(),
            turnNotices(turn().copy(executionKind = "terminal", terminalOutcome = "completed", settled = true)),
        )
    }

    @Test fun `a missing finish is neutral only with evidence the turn ended or explicit unfinished status`() {
        val inFlight = request("first", 2, 1, "in_flight")
        val settledButUnknown = turn().copy(executionKind = "unknown", settled = true)
        val terminal = turn().copy(executionKind = "terminal")
        val timestampedLegacy = settledButUnknown.copy(completedAt = "2026-11-29T00:00:00Z")
        assertEquals(ModelRequestPresentationStatus.InFlight, presentRequest(inFlight, settledButUnknown).status)
        val missing = presentRequest(inFlight, terminal).status
        assertEquals(ModelRequestPresentationStatus.Unfinished, missing)
        assertEquals(StatusTone.Neutral, missing.tone)
        assertEquals("No completion recorded", UiCopy.translate(missing.label, "en"))
        assertEquals("未记录结束状态", UiCopy.translate(missing.label, "zh"))
        assertEquals(missing, presentRequest(inFlight, timestampedLegacy).status)
        assertEquals(missing, presentRequest(request("first", 2, 1, "unfinished")).status)
    }

    @Test fun `raw summaries errors unknown category strings and malformed data do not reach presentation`() {
        val future = activity("model_request", "future", 5, 1) {
            put("model_ref", "https://example.invalid/secret")
            put("provider", "fixture")
            put("status", buildJsonObject { put("message", "secret") })
            put("duration_ms", "12")
            put("failure_kind", "secret raw error")
        }
        val row = presentRequest(future, turn().copy(executionKind = "terminal"))
        assertEquals(ModelRequestPresentationStatus.Unknown, row.status)
        assertEquals(StatusTone.Neutral, row.status.tone)
        assertEquals("Status unavailable", UiCopy.translate(row.status.label, "en"))
        assertEquals(ModelRequestPresentationStatus.Unknown, presentRequest(request("future", 5, 1, "future_status")).status)
        assertEquals(ModelRequestPresentationStatus.Aborted, presentRequest(request("aborted", 6, 1, "aborted")).status)
        assertEquals("fixture", row.route)
        assertNull(row.durationMillis)
        assertNull(row.failureLabel)
        assertNull(presentRequest(request("first", 2, 1, "failed", failure = "secret error")).failureLabel)
        val switched = activity("model_switch", "route", 6, 1) {
            put("from_provider", "fixture")
            put("to_provider", "fallback")
            put("reason_category", "secret raw reason")
        }
        assertEquals(ModelActivityPresentation.Switch("fixture", "fallback", null), modelActivityPresentation(switched, false))
        assertNull(modelActivityPresentation(activity("message", "assistant", 7, 1) {}, false))
    }

    @Test fun `only a known terminal request shows numeric duration and route labels do not repeat provider`() {
        val routed = activity("model_switch", "route", 3, 1) {
            put("from_provider", "fixture")
            put("from_model_ref", "fixture@default/primary")
            put("to_provider", "backup")
            put("to_model_ref", "secondary")
        }
        assertEquals(
            ModelActivityPresentation.Switch("fixture@default/primary", "backup / secondary", null),
            modelActivityPresentation(routed, false),
        )
        val legacy = activity("model_request", "legacy", 2, 1) {
            put("provider", "fixture")
            put("model_ref", "fixture/primary")
            put("status", "succeeded")
        }
        assertEquals("fixture/primary", presentRequest(legacy).route)
        for (status in listOf("in_flight", "unfinished", "future")) {
            assertNull(presentRequest(request("first", 2, 1, status, duration = 12)).durationMillis)
        }
        for (status in listOf("succeeded", "failed", "aborted")) {
            assertEquals(12L, presentRequest(request("first", 2, 1, status, duration = 12)).durationMillis)
        }
        assertNull(presentRequest(request("first", 2, 1, "failed", duration = -1)).durationMillis)
        assertEquals("999 ms", modelDurationText(999, "ms", "s"))
        assertEquals("1.0 s", modelDurationText(1000, "ms", "s"))
        assertEquals("1.3 秒", modelDurationText(1250, "毫秒", "秒"))
    }

    @Test fun `paged windows are re-read only while a pending request sits outside the tail page`() {
        val older = request("older", 2, 1, "in_flight")
        val tail = request("tail", 4, 1, "in_flight")
        val settled = request("older", 2, 2, "succeeded", duration = 5)

        assertTrue(needsOlderActivityRefresh(listOf(older, tail), setOf(tail.id)))
        assertFalse(needsOlderActivityRefresh(listOf(older, tail), setOf(older.id, tail.id)))
        assertFalse(needsOlderActivityRefresh(listOf(settled), emptySet()))

        val rebuilt = mergeActivityWindows(listOf(listOf(tail), listOf(older), listOf(settled)))
        assertEquals(listOf(settled, tail), rebuilt)
        assertEquals(ModelRequestPresentationStatus.Succeeded, presentRequest(rebuilt[0]).status)
    }

    @Test fun `paged window merge prefers the fresh non-model row and orders activity keys`() {
        val tool = HolonConversationActivity("tool:1", "tool", "private summary", 9, null, buildJsonObject {
            put("summary", "private summary")
        })
        val olderTool = tool.copy(eventSeq = 1)
        val earlierAtSameSequence = request("model", 9, 1, "in_flight")
        val rebuilt = mergeActivityWindows(listOf(listOf(tool), listOf(olderTool, earlierAtSameSequence)))
        assertEquals(listOf(earlierAtSameSequence, tool), rebuilt)
    }

    @Test fun `a sliding tail publishes immediately and repair preserves rows until it refreshes their revisions`() {
        val started = request("model:105", 105, 1, "in_flight")
        val settled = request("model:105", 105, 2, "succeeded", duration = 5)
        val previous = detail((21L..200).map { if (it == 105L) started else tool(it) }, "stale-before-21")
        val tail = detail((111L..210).map(::tool), "before-111")
        val repair = ActivityPageRepair(tail, previous.activities)
        assertFalse(repair.covered)
        assertEquals("before-111", repair.display().nextBeforeCursor)
        assertEquals((205L..210).toList(), repair.display().activities.takeLast(6).map { it.eventSeq })
        assertEquals(started, repair.display().activities.single { it.id == started.id })
        val advanced = requireNotNull(repair.append("before-111",
            detail((31L..110).map { if (it == 105L) settled else tool(it) }, "before-31")))
        assertEquals("before-31", advanced.cursor)
        assertEquals(settled, advanced.display().activities.single { it.id == started.id })
        val done = requireNotNull(advanced.append("before-31", detail((1L..30).map(::tool), null)))
        assertTrue(done.covered)
        val refreshed = done.display()
        assertEquals((1L..210).toList(), refreshed.activities.map { it.eventSeq })
        assertEquals(settled, refreshed.activities.single { it.id == started.id })
        assertEquals((205L..210).toList(), refreshed.activities.takeLast(6).map { it.eventSeq })
        assertFalse(refreshed.hasMore)
        assertNull(refreshed.nextBeforeCursor)
    }

    @Test fun `paged refresh retains progress across overlapping tails and rejects stale pages`() {
        val previous = detail(listOf(tool(21), tool(80), tool(105)), "old")
        val tail = detail(listOf(tool(111), tool(210)), "fresh")
        val older = detail(listOf(tool(10), tool(105)), "fresh-deepest")
        val repair = ActivityPageRepair(tail, previous.activities)
        val moved = repair.updateTail(detail(listOf(tool(210), tool(211)), "new-tail"))
        assertNull(moved.append("new-tail", older))
        assertNull(moved.append("fresh", older.copy(eventLogEpoch = "new-epoch")))
        assertEquals("fresh", moved.display().nextBeforeCursor)
        assertTrue(moved.display().activities.containsAll(previous.activities))
        val refreshed = requireNotNull(moved.append("fresh", older)).display()
        assertTrue(refreshed.hasMore)
        assertEquals("fresh-deepest", refreshed.nextBeforeCursor)
        assertTrue(tool(211) in refreshed.activities)
    }

    @Test fun `repair rechecks a request swept before a later checkpoint settles it`() = runTest {
        val pending = request("request", 80, 1, "in_flight")
        val settled = request("request", 80, 2, "succeeded")
        val before = listOf(tool(20), pending, tool(105))
        var repair: ActivityPageRepair? = ActivityPageRepair(detail(listOf(tool(110)), "A", 10), before)
        val deeperRequested = CompletableDeferred<Unit>()
        val deeper = CompletableDeferred<HolonConversationDetail>()
        val reads = mutableListOf<String>()
        val worker = launch {
            repairActivityPages(
                current = { repair },
                load = { cursor ->
                    reads += cursor
                    when (cursor) {
                        "A" -> detail(listOf(tool(105), pending), "deeper", 10)
                        "deeper" -> {
                            deeperRequested.complete(Unit)
                            deeper.await()
                        }
                        "B" -> detail(listOf(tool(105), settled, tool(20)), "older", 11)
                        else -> error("Unexpected cursor: $cursor")
                    }
                },
                publish = { repair = it },
            )
        }
        // Allow A to publish and the next historical request to start.
        deeperRequested.await()
        assertEquals(listOf("A", "deeper"), reads)
        repair = requireNotNull(repair).updateTail(detail(listOf(tool(111), tool(110)), "B", 11))
        deeper.complete(detail(listOf(tool(20)), "older", 11))
        worker.join()
        assertEquals(listOf("A", "deeper", "B"), reads)
        val final = requireNotNull(repair)
        assertTrue(final.covered)
        assertEquals(listOf(tool(20), settled, tool(105), tool(110), tool(111)), final.display().activities)
        assertEquals("older", final.display().nextBeforeCursor)
    }

    @Test fun `pending older request at the newest observed revision does not restart paging`() {
        val pending = request("request", 80, 2, "in_flight")
        val repair = ActivityPageRepair(detail(listOf(tool(110)), "A", 10), listOf(pending))
            .updateTail(detail(listOf(tool(111), tool(110)), "B", 11))
        val final = requireNotNull(repair.append("A", detail(listOf(pending), "older", 11)))
        assertTrue(final.covered)
        assertNull(final.cursor)
        assertEquals("older", final.display().nextBeforeCursor)
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun `continuous revision churn backs off repeated repair sweeps without forgetting the target`() = runTest {
        val pending = request("request", 80, 1, "in_flight")
        val settled = request("request", 80, 2, "succeeded")
        var repair = ActivityPageRepair(detail(listOf(tool(110)), "A", 10), listOf(tool(20), pending))
        val reads = mutableListOf<String>()
        var revision = 10L
        val worker = launch {
            repairActivityPages(
                current = { repair },
                load = { cursor ->
                    reads += cursor
                    when (cursor) {
                        "A" -> detail(listOf(if (revision == 12L) settled else pending), "deeper", revision)
                        "deeper" -> detail(listOf(tool(20)), "older", ++revision)
                        else -> error("Unexpected cursor: $cursor")
                    }
                },
                publish = { repair = it },
            )
        }
        advanceTimeBy(540)
        runCurrent()
        assertEquals(listOf("A", "deeper", "A", "deeper"), reads)
        assertTrue(pending in repair.display().activities)
        advanceTimeBy(999)
        runCurrent()
        assertEquals(4, reads.size)
        advanceTimeBy(1)
        runCurrent()
        assertEquals(5, reads.size)
        worker.join()
        assertTrue(repair.covered)
        assertEquals(listOf(tool(20), settled, tool(110)), repair.display().activities)
        assertEquals(listOf("A", "deeper", "A", "deeper", "A", "deeper"), reads)
    }

    @Test fun `an obsolete read failure cannot stop its replacement cursor chain`() = runTest {
        var repair: ActivityPageRepair? = ActivityPageRepair(
            detail(listOf(tool(110)), "A"), listOf(tool(80), tool(105)),
        )
        val started = CompletableDeferred<Unit>()
        val failOldRead = CompletableDeferred<Unit>()
        val reads = mutableListOf<String>()
        val worker = launch {
            repairActivityPages(
                current = { repair },
                load = { cursor ->
                    reads += cursor
                    if (cursor == "A") {
                        started.complete(Unit)
                        failOldRead.await()
                        error("Superseded HTTP request failed")
                    }
                    assertEquals("B", cursor)
                    detail(listOf(tool(110), tool(105), tool(80)), "older")
                },
                publish = { repair = it },
            )
        }
        started.await()
        repair = requireNotNull(repair).updateTail(detail(listOf(tool(220)), "B"))
        failOldRead.complete(Unit)
        worker.join()
        assertEquals(listOf("A", "B"), reads)
        assertTrue(requireNotNull(repair).covered)
    }

    private fun detail(rows: List<HolonConversationActivity>, next: String?, revision: Long? = null) = HolonConversationDetail(
        activities = rows, coverageKind = "complete", coverageReason = null, eventLogEpoch = "epoch",
        hasMore = next != null, nextBeforeCursor = next, raw = buildJsonObject {
            revision?.let { put("detail_revision", it) }
        },
    )

    private fun tool(seq: Long) = HolonConversationActivity("tool:$seq", "tool", "", seq, null, buildJsonObject {})

    private fun presentRequest(activity: HolonConversationActivity, turn: HolonConversationTurn = turn()) =
        assertIs<ModelActivityPresentation.Request>(modelActivityPresentation(activity, turn.hasModelRequestTurnEnd))

    private fun modelRowKeys(activities: List<HolonConversationActivity>) =
        turnProcessRows(turn(), activities).map { it.key }

    private fun turn() = HolonConversationTurn(
        id = "turn", summary = "", presentationClass = "operator", inputs = emptyList(), executionKind = "active",
        terminalOutcome = null, resultKind = "none", attentionKind = null, briefIds = emptyList(),
        startedAt = null, completedAt = null, settled = false, raw = buildJsonObject {},
    )

    private fun request(
        id: String,
        seq: Long,
        revision: Long,
        status: String,
        duration: Long? = null,
        failure: String? = null,
        route: String = "fixture@default/primary-model",
    ) = activity("model_request", id, seq, revision) {
        put("status", status)
        put("model_ref", route)
        duration?.let { put("duration_ms", it) }
        failure?.let { put("failure_kind", it) }
    }

    private fun activity(
        kind: String,
        id: String,
        seq: Long,
        revision: Long,
        fields: kotlinx.serialization.json.JsonObjectBuilder.() -> Unit,
    ) = HolonConversationActivity("$kind:$id", kind, "private summary", seq, revision, buildJsonObject {
        put("summary", "private summary")
        put("error", "raw provider body")
        fields()
    })
}
