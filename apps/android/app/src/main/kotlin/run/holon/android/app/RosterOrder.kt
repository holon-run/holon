package run.holon.android.app

import java.text.Collator
import java.time.Instant
import java.time.temporal.ChronoUnit
import run.holon.android.sdk.AgentSummary

// Keep in sync with web-gui/app/src/app/sidebar-roster.ts.
internal data class RankedAgent(
    val agent: AgentSummary,
    val stoppedLast: Boolean,
    val activity: Instant,
    val parentActivity: Instant,
) {
    val label = agent.displayName.trim().ifEmpty { agent.id }.lowercase()

    // A child's final brief should not lift its parent just before the child folds away.
    fun withChildren(active: List<RankedAgent>): RankedAgent =
        if (active.isEmpty()) this else copy(
            stoppedLast = stoppedLast && active.all { it.stoppedLast },
            activity = maxOf(activity, active.maxOf { it.parentActivity }),
        )
}

internal fun rosterOrder(): Comparator<RankedAgent> {
    val collator = Collator.getInstance()
    return compareBy<RankedAgent> { it.stoppedLast }
        .thenByDescending { it.activity }
        .thenBy(collator) { it.label }
        .thenBy(collator) { it.agent.id }
}

private fun rosterTime(value: String?): Instant =
    activityTime(value)?.truncatedTo(ChronoUnit.MILLIS) ?: Instant.MIN

internal fun HolonUiState.rankedAgents(): List<RankedAgent> =
    agents.map { agent ->
        val operatorActivity = maxOf(
            rosterTime(operatorPreviews[agent.id]?.createdAt),
            rosterTime(agent.operatorAttentionSince),
        )
        RankedAgent(
            agent = agent,
            stoppedLast = agent.operatorAttentionKind == null && agent.statusPresentation().kind == AgentStatusKind.Stopped,
            activity = maxOf(operatorActivity, rosterTime(agent.latestBrief?.createdAt)),
            parentActivity = operatorActivity,
        )
    }.sortedWith(rosterOrder())
