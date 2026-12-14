package run.holon.android.app

import run.holon.android.sdk.AgentSummary
import run.holon.android.sdk.FoldedSubagentPage

internal const val SubagentPageSize = 5

internal enum class SubagentAction { Toggle, More, Load }

internal data class SubagentWindow(
    val expanded: Boolean = false,
    val limit: Int = SubagentPageSize,
    val page: FoldedSubagentPage? = null,
    val request: Any? = null,
    val failed: Boolean = false,
) {
    fun append(next: FoldedSubagentPage): SubagentWindow = copy(
        request = null,
        failed = false,
        page = FoldedSubagentPage(
            (page?.agents.orEmpty() + next.agents).distinctBy { it.id },
            next.nextCursor?.takeUnless { it == page?.nextCursor },
        ),
    )
}

internal data class AgentGroup(
    val root: AgentSummary,
    val children: List<AgentSummary>,
    val total: Int,
    val running: Int,
    val replies: Int,
    val attention: Int,
    val expanded: Boolean,
    val searchExpanded: Boolean,
    val showMore: Boolean,
    val loadPage: Boolean,
    val window: SubagentWindow,
)

private val AgentSummary.supervisor: String?
    get() = if (lifecycleAttachment == "supervision_attached") rootSupervisorAgentId ?: directSupervisorAgentId else null

internal fun AgentsUiState.reconcileSubagents(next: List<AgentSummary>, refresh: Boolean): Map<String, SubagentWindow> {
    if (subagents.isEmpty()) return emptyMap()
    val before = agents.associateBy { it.id }
    val after = next.associateBy { it.id }
    val changed = (before.keys + after.keys).filter { before[it]?.supervisor != after[it]?.supervisor }
        .flatMap { listOfNotNull(before[it]?.supervisor, after[it]?.supervisor) }.toSet()
    return subagents.filterKeys { it in after && before[it]?.incarnation == after[it]?.incarnation }
        .mapValues { (id, window) ->
            if (refresh || id in changed || before[id]?.foldedSubagentCount != after[id]?.foldedSubagentCount) {
                SubagentWindow(expanded = window.expanded)
            } else window
        }
}

private fun AgentSummary.requiresReply() = operatorAttentionKind == "waiting_for_operator" || needsReply()

private fun AgentSummary.matches(query: String) = displayName.contains(query, true) || id.contains(query, true)

// Keep the regular roster authoritative when an idle child becomes active between requests.
internal fun HolonUiState.agentGroups(): List<AgentGroup> {
    val ids = agents.mapTo(mutableSetOf()) { it.id }
    val roots = agents.filter { it.lifecycleAttachment != "supervision_attached" }.mapTo(mutableSetOf()) { it.id }
    val byRoot = rankedAgents().groupBy { it.agent.supervisor?.takeIf(roots::contains) }
    val query = search.trim()
    val order = rosterOrder()
    return byRoot[null].orEmpty().mapNotNull { rankedRoot ->
        val root = rankedRoot.agent
        val window = agentsState.subagents[root.id] ?: SubagentWindow()
        val rankedChildren = byRoot[root.id].orEmpty()
        val active = rankedChildren.map { it.agent }
        val folded = window.page?.agents.orEmpty().filterNot { it.id in ids }
        val all = active + folded
        val rootMatches = query.isEmpty() || root.matches(query)
        val matchingActive = if (query.isEmpty()) emptyList() else rankedChildren.filter { it.agent.matches(query) }
        val matches = if (query.isEmpty()) emptyList() else matchingActive.map { it.agent } + folded.filter { it.matches(query) }
        if (matches.isEmpty() && !rootMatches) return@mapNotNull null
        val expanded = window.expanded || matches.isNotEmpty()
        val morePages = window.page?.let { it.nextCursor != null } ?: (root.foldedSubagentCount > 0)
        val normalWindow = expanded && matches.isEmpty()
        val needsPage = normalWindow && morePages && all.size < window.limit
        rankedRoot.withChildren(if (rootMatches) rankedChildren else matchingActive) to AgentGroup(
            root = root,
            children = when {
                !expanded -> emptyList()
                matches.isNotEmpty() -> matches
                else -> all.take(window.limit)
            },
            total = active.size + if (morePages) maxOf(root.foldedSubagentCount, folded.size) else folded.size,
            running = active.count { it.statusPresentation().kind == AgentStatusKind.Running },
            replies = active.count { it.requiresReply() },
            attention = active.count { it.operatorAttentionKind != null && !it.requiresReply() },
            expanded = expanded,
            searchExpanded = matches.isNotEmpty(),
            showMore = normalWindow && !needsPage && (all.size > window.limit || morePages),
            loadPage = needsPage,
            window = window,
        )
    }.sortedWith(compareBy(order) { it.first }).map { it.second }
}
