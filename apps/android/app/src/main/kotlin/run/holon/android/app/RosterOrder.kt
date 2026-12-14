package run.holon.android.app

import java.text.Collator
import java.time.Instant
import java.time.temporal.ChronoUnit
import run.holon.android.sdk.AgentSummary

// Keep in sync with web-gui/app/src/app/sidebar-roster.ts.
internal data class RankedAgent(
    val agent: AgentSummary,
    val tier: Int,
    val activity: Instant,
) {
    val label = agent.displayName.trim().ifEmpty { agent.id }.lowercase()

    // The highest tier and newest activity may come from different children.
    fun withChildren(active: List<RankedAgent>): RankedAgent =
        if (active.isEmpty()) this else copy(
            tier = minOf(tier, active.minOf { it.tier }),
            activity = maxOf(activity, active.maxOf { it.activity }),
        )
}

internal fun rosterOrder(): Comparator<RankedAgent> {
    val collator = Collator.getInstance()
    return compareBy<RankedAgent> { it.tier }
        .thenByDescending { it.activity }
        .thenBy(collator) { it.label }
        .thenBy(collator) { it.agent.id }
}

internal fun HolonUiState.rankedAgents(): List<RankedAgent> =
    agents.map { agent ->
        val status = agent.statusPresentation().kind
        val tier = when {
            agent.runtimeStatus.trim().equals("booting", ignoreCase = true) || status == AgentStatusKind.Running -> 0
            status == AgentStatusKind.Stopped && agent.operatorAttentionKind == null -> 2
            else -> 1
        }
        val activity = listOfNotNull(
            activityTime(agent.latestBrief?.createdAt),
            activityTime(operatorPreviews[agent.id]?.createdAt),
            activityTime(agent.operatorAttentionSince),
        ).maxOrNull()?.truncatedTo(ChronoUnit.MILLIS) ?: Instant.MIN
        RankedAgent(agent, tier, activity)
    }.sortedWith(rosterOrder())
