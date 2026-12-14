package run.holon.android.app

import kotlin.test.*
import run.holon.android.sdk.AgentSummary
import run.holon.android.sdk.FoldedSubagentPage
import run.holon.android.sdk.HolonLatestBrief

class SubagentGroupsTest {
    private fun agent(id: String) = AgentSummary(id, id, false, "active", "awake_idle", "", pending = 0, currentRunId = null)
    private val root = agent("root").copy(foldedSubagentCount = 8, incarnation = 1)
    private fun child(id: String) = agent(id).copy(lifecycleAttachment = "supervision_attached", rootSupervisorAgentId = root.id)

    @Test fun `running and reply counts stay visible without lifting a collapsed group`() {
        val nested = child("nested").copy(directSupervisorAgentId = "worker", operatorAttentionKind = "waiting_for_operator")
        val worker = child("worker").copy(schedulingPosture = "active_turn")
        val state = HolonUiState(agents = listOf(agent("aa"), worker, root, nested))
        val group = state.agentGroups().last()
        assertEquals(root, group.root)
        assertEquals(10, group.total)
        assertEquals(1, group.running)
        assertEquals(1, group.replies)
        assertTrue(group.children.isEmpty())
        assertFalse(group.loadPage)
        val open = state.copy(subagents = mapOf(root.id to SubagentWindow(expanded = true))).agentGroups().last()
        assertEquals(listOf(nested, worker), open.children)
        assertTrue(open.loadPage)
    }

    @Test fun `active child chat lifts the group but running and folded history do not`() {
        val running = child("worker").copy(schedulingPosture = "active_turn")
        val other = agent("other").copy(schedulingPosture = "active_turn")
        val reply = child("reply").copy(operatorAttentionKind = "waiting_for_operator")
        val folded = child("history").copy(runtimeStatus = "booting")
        val state = HolonUiState(
            agents = listOf(other, root, running, reply),
            operatorPreviews = mapOf(
                "other" to OperatorPreview("other", "2026-09-20T12:00:00Z"),
                "reply" to OperatorPreview("reply", "2026-09-20T13:00:00Z"),
                "history" to OperatorPreview("history", "2026-09-20T14:00:00Z"),
            ),
        )
        assertEquals(root, state.agentGroups().first().root)
        val page = SubagentWindow(expanded = true, page = FoldedSubagentPage(listOf(folded), null))
        val open = state.copy(subagents = mapOf(root.id to page))
        assertEquals(listOf(reply, running, folded), open.agentGroups().first().children)
        assertEquals(other, open.copy(agents = listOf(other, root, running)).agentGroups().first().root)
        assertEquals(root, open.copy(agents = listOf(other, root, reply)).agentGroups().first().root)
    }

    @Test fun `a final brief reorders siblings without moving the group before the child folds`() {
        val other = agent("other")
        val sibling = child("a")
        val worker = child("worker").copy(schedulingPosture = "active_turn")
        val done = worker.copy(
            schedulingPosture = "awake_idle",
            latestBrief = HolonLatestBrief("final", "2026-09-20T14:00:00Z", "done", 1),
        )
        val state = HolonUiState(
            agents = listOf(root, sibling, other),
            operatorPreviews = mapOf("other" to OperatorPreview("hello", "2026-09-20T12:00:00Z")),
        ).copy(subagents = mapOf(root.id to SubagentWindow(expanded = true)))
        fun children(agents: List<AgentSummary>): List<AgentSummary> {
            val groups = state.copy(agents = agents).agentGroups()
            assertEquals(listOf(other, root), groups.map { it.root })
            return groups.last().children
        }
        assertEquals(listOf(sibling, worker), children(state.agents + worker))
        assertEquals(listOf(done, sibling), children(state.agents + done))
        assertEquals(listOf(sibling), children(state.agents))
    }

    @Test fun `stopped parent leaves the last tier only for an active roster child outside it`() {
        val stopped = root.copy(runtimeStatus = "stopped")
        val other = agent("z")
        val idle = child("idle")
        val state = HolonUiState(agents = listOf(stopped, other))
        fun first(child: AgentSummary) = state.copy(agents = state.agents + child).agentGroups().first().root
        assertEquals(other, first(idle.copy(runtimeStatus = "stopped")))
        assertEquals(stopped, first(idle))
    }

    @Test fun `only matching active children rank a group unless the root itself matches`() {
        val worker = child("worker").copy(
            operatorAttentionKind = "waiting_for_operator",
            operatorAttentionSince = "2026-09-20T13:00:00Z",
        )
        val match = child("match-root")
        val other = agent("another-match-root")
        val state = HolonUiState(agents = listOf(root, worker, match, other))
        fun roots(query: String) = state.copy(search = query).agentGroups().map { it.root }
        assertEquals(listOf(other, root), roots("match"))
        assertEquals(listOf(root, other), roots("root"))
    }

    @Test fun `old servers independent agents and orphans never lose rows`() {
        val legacy = agent("old")
        val independent = agent("other").copy(lifecycleAttachment = "independent", directSupervisorAgentId = root.id)
        val orphan = child("orphan").copy(rootSupervisorAgentId = "absent")
        val agents = listOf(root, legacy, independent, orphan)
        assertEquals(agents.toSet(), HolonUiState(agents = agents).agentGroups().map { it.root }.toSet())
    }

    @Test fun `local first five then folded pages deduplicate with live rows and search ignores the cap`() {
        val active = (1..5).map { child("live$it") }
        val state = HolonUiState(agents = active + root)
        fun group(window: SubagentWindow, query: String = "") =
            state.copy(subagents = mapOf(root.id to window), search = query).agentGroups().single()
        val first = SubagentWindow(expanded = true)
        assertTrue(group(first).showMore)
        assertFalse(group(first).loadPage)
        val more = first.copy(limit = 10)
        assertTrue(group(more).loadPage)
        val result = more.append(FoldedSubagentPage(listOf(child("idle"), child("live1")), "cursor"))
            .append(FoldedSubagentPage(listOf(child("idle"), child("match")), null))
        assertEquals(7, group(result).children.size)
        assertFalse(group(result).showMore)
        assertFalse(group(result).loadPage)
        val collapsed = result.copy(expanded = false, limit = 5)
        assertEquals(listOf(child("match")), group(collapsed, "MAT").children)
        assertFalse(group(collapsed).expanded)
    }

    @Test fun `snapshot changes discard old pages and requests but preserve disclosure for the same root`() {
        val window = SubagentWindow(expanded = true, request = Any(), page = FoldedSubagentPage(listOf(child("idle")), "c"))
        val state = AgentsUiState(agents = listOf(root), subagents = mapOf(root.id to window))
        assertEquals(window, state.reconcileSubagents(listOf(root), false)[root.id])
        assertEquals(SubagentWindow(expanded = true), state.reconcileSubagents(listOf(root, child("idle")), false)[root.id])
        assertEquals(SubagentWindow(expanded = true), state.reconcileSubagents(listOf(root), true)[root.id])
        assertTrue(state.reconcileSubagents(listOf(root.copy(incarnation = 2)), false).isEmpty())
        assertTrue(state.reconcileSubagents(emptyList(), false).isEmpty())
    }
}
