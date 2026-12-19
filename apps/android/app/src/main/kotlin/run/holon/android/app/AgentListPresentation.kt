package run.holon.android.app

import java.time.Instant
import run.holon.android.sdk.AgentSummary
import run.holon.android.sdk.HolonConversationSnapshot
import run.holon.android.sdk.HolonModelOption

internal data class OperatorPreview(val text: String, val createdAt: String?)

/** Only operator-visible input from the newest turn, never internal/tool text. */
internal fun HolonConversationSnapshot.operatorPreview(): OperatorPreview? {
    val turn = turns.lastOrNull() ?: return null
    if (turn.briefIds.isNotEmpty()) return null
    val input = turn.inputs.lastOrNull {
        it.presentationClass == "operator" || (it.presentationClass == null && turn.presentationClass == "operator")
    } ?: return null
    return input.preview.takeIf(String::isNotBlank)?.let { OperatorPreview(it, input.createdAt ?: turn.startedAt) }
}

internal fun activityTime(value: String?): Instant? = value?.let { runCatching { Instant.parse(it) }.getOrNull() }

internal fun AgentSummary.inputPreview(preview: OperatorPreview?): String? {
    val brief = latestBrief
    return preview?.takeIf {
        brief == null || (activityTime(it.createdAt)?.let { inputAt ->
            activityTime(brief.createdAt)?.let { briefAt -> inputAt > briefAt }
        } == true)
    }?.text
}

internal fun commonModelOptions(options: List<HolonModelOption>, agents: List<AgentSummary>, currentModel: String): List<HolonModelOption> {
    val usage = agents.map { it.effectiveModel }.filter(String::isNotBlank).groupingBy { it }.eachCount()
    return options.filter { it.model in usage || it.model == currentModel }
        .sortedWith(compareByDescending<HolonModelOption> { it.model == currentModel }
            .thenByDescending { usage[it.model] ?: 0 }.thenBy { it.displayName.lowercase() })
}

/** Hide models that cannot be selected, but keep the agent's current model visible for explanation. */
internal fun modelPickerOptions(options: List<HolonModelOption>, currentModel: String): List<HolonModelOption> =
    options.filter { it.available || it.model == currentModel }

/** Reasoning-effort choices for one model; null is the runtime default and needs no server value. */
internal fun modelPickerEffortChoices(option: HolonModelOption?): List<String?> {
    val values = option?.reasoningEffortOptions.orEmpty().map(String::trim).filter(String::isNotEmpty).distinct()
    return if (values.isEmpty()) emptyList() else listOf<String?>(null) + values
}

/** Models with effort choices open a configuration step instead of applying on tap. */
internal fun modelPickerNeedsEffortStep(option: HolonModelOption?): Boolean = modelPickerEffortChoices(option).isNotEmpty()

/** Keep the agent's existing effort override when its model is reopened for configuration. */
internal fun initialModelEffort(agent: AgentSummary, model: String, option: HolonModelOption?): String? {
    if (agent.modelSource != "agent_override" || agent.effectiveModel != model) return null
    val current = agent.overrideReasoningEffort?.takeIf(String::isNotBlank) ?: return null
    return current.takeIf { modelPickerEffortChoices(option).contains(it) }
}

internal fun HolonUiState.hasStandaloneActivity(): Boolean =
    selectedActivity != null && (fullScreenTurn || selectedTurn == null) &&
        selectedWorkItem == null && selectedBrief == null && agentSection == AgentSection.Results
