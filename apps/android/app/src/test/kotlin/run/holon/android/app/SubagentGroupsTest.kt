package run.holon.android.app

import kotlin.test.*
import run.holon.android.sdk.AgentSummary
import run.holon.android.sdk.FoldedSubagentPage

class SubagentGroupsTest {
    private fun agent(id: String) = AgentSummary(id, id, false, "active", "awake_idle", "", pending = 0, currentRunId = null)
    private val root = agent("root").copy(foldedSubagentCount = 8, incarnation = 1)
    private fun child(id: String) = agent(id).copy(lifecycleAttachment = "supervision_attached", rootSupervisorAgentId = root.id)

    @Test fun `reply raises a collapsed group and descendants stay one level deep`() {
        val nested = child("nested").copy(directSupervisorAgentId = "worker", operatorAttentionKind = "waiting_for_operator")
        val worker = child("worker").copy(schedulingPosture = "active_turn")
        val state = HolonUiState(agents = listOf(agent("aa"), worker, root, nested))
        val group = state.agentGroups().first()
        assertEquals(root, group.root)
        assertEquals(10, group.total)
        assertEquals(1, group.running)
        assertEquals(1, group.replies)
        assertTrue(group.children.isEmpty())
        assertFalse(group.loadPage)
        val open = state.copy(subagents = mapOf(root.id to SubagentWindow(expanded = true))).agentGroups().first()
        assertEquals(listOf(nested, worker), open.children)
        assertTrue(open.loadPage)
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
