package run.holon.android.sdk

import run.holon.client.wire.generated.models.AgentListEntry
import run.holon.client.wire.generated.models.SubagentListItem

public data class HolonAcpModelChoice(
    val id: String,
    val name: String,
)

public data class HolonAcpThinkingChoice(
    val value: String,
    val name: String,
)

public data class HolonAcpModelView(
    val currentModel: String?,
    val requestedModel: String?,
    val choices: List<HolonAcpModelChoice>,
    val currentThinkingLevel: String?,
    val requestedThinkingLevel: String?,
    val thinkingChoices: List<HolonAcpThinkingChoice>,
    val modelFailure: String? = null,
    val thinkingFailure: String? = null,
    val canRefreshChoices: Boolean = false,
    val lastConfirmedModel: String? = null,
    val lastConfirmedThinkingLevel: String? = null,
    val modelAttempt: String? = null,
)

public data class AgentSummary(
    val id: String,
    val displayName: String,
    val isDefault: Boolean,
    val registryStatus: String,
    val runtimeStatus: String,
    val effectiveModel: String,
    val modelSource: String = "runtime_default",
    val overrideModel: String? = null,
    val overrideReasoningEffort: String? = null,
    val acpModel: HolonAcpModelView? = null,
    val pending: Int,
    val currentRunId: String?,
    val schedulingPosture: String = "unknown",
    val postureReason: String? = null,
    val waitingReason: String? = null,
    val currentWorkItemId: String? = null,
    val workspaceLabel: String? = null,
    val workspaceId: String? = null,
    val executionRootId: String? = null,
    val workspaceProjectionKind: String? = null,
    val latestBrief: HolonLatestBrief? = null,
    val incarnation: Int? = null,
    val lifecycleAttachment: String? = null,
    val directSupervisorAgentId: String? = null,
    val rootSupervisorAgentId: String? = null,
    val foldedSubagentCount: Int = 0,
    val operatorAttentionKind: String? = null,
    val operatorAttentionSince: String? = null,
)

internal fun AgentListEntry.toAgentSummary(): AgentSummary =
    AgentSummary(
        id = identity.agentId,
        displayName = identity.name ?: identity.agentId,
        isDefault = identity.isDefaultAgent,
        registryStatus = identity.status.value,
        runtimeStatus = status.value,
        effectiveModel = model.effectiveModel,
        modelSource = model.source.value,
        overrideModel = model.overrideModel,
        overrideReasoningEffort = model.overrideReasoningEffort,
        acpModel = runtimeModel?.acp?.let { acp ->
            HolonAcpModelView(
                currentModel = acp.currentModel,
                requestedModel = acp.requestedModel,
                choices = acp.choices.map { HolonAcpModelChoice(it.id, it.name) },
                currentThinkingLevel = acp.currentThinkingLevel,
                requestedThinkingLevel = acp.requestedThinkingLevel,
                thinkingChoices = acp.thinkingChoices.orEmpty().map { HolonAcpThinkingChoice(it.value, it.name) },
                modelFailure = acp.failure,
                thinkingFailure = acp.thinkingFailure,
                canRefreshChoices = acp.canRefreshChoices == true,
                lastConfirmedModel = acp.lastConfirmedModel,
                lastConfirmedThinkingLevel = acp.lastConfirmedThinkingLevel,
                modelAttempt = acp.attempt?.value,
            )
        } ?: executionDriver?.kind?.value
            ?.takeIf { it == "acp" }
            ?.let {
                // Older runtimes expose the driver but omit runtime_model.
                // Keep the ACP picker visible so it can refresh live choices.
                HolonAcpModelView(
                    currentModel = null,
                    requestedModel = null,
                    choices = emptyList(),
                    currentThinkingLevel = null,
                    requestedThinkingLevel = null,
                    thinkingChoices = emptyList(),
                    canRefreshChoices = true,
                )
            },
        pending = pending ?: 0,
        currentRunId = currentRunId,
        schedulingPosture = schedulingPosture?.posture?.value ?: "unknown",
        postureReason = schedulingPosture?.reason,
        waitingReason = waitingReason?.value,
        currentWorkItemId = schedulingPosture?.workItemId,
        workspaceLabel = activeWorkspaceEntry?.workspaceAnchor,
        workspaceId = activeWorkspaceEntry?.workspaceId,
        executionRootId = activeWorkspaceEntry?.executionRootId,
        workspaceProjectionKind = activeWorkspaceEntry?.projectionKind?.value,
        incarnation = identity.incarnation,
        lifecycleAttachment = lifecycleAttachment?.value,
        directSupervisorAgentId = directSupervisorAgentId,
        rootSupervisorAgentId = rootSupervisorAgentId,
        foldedSubagentCount = foldedSubagentCount ?: 0,
        operatorAttentionKind = operatorAttention?.kind?.value,
        operatorAttentionSince = operatorAttention?.since,
    )

public data class FoldedSubagentPage(
    val agents: List<AgentSummary>,
    val nextCursor: String?,
)

internal fun SubagentListItem.toAgentSummary(rootId: String): AgentSummary =
    AgentSummary(
        id = identity.agentId,
        displayName = identity.name ?: identity.agentId,
        isDefault = identity.isDefaultAgent,
        registryStatus = identity.status.value,
        runtimeStatus = status.value,
        effectiveModel = "", // Folded entries do not include model information.
        pending = 0,
        currentRunId = null,
        schedulingPosture = schedulingPosture.posture.value,
        postureReason = schedulingPosture.reason,
        currentWorkItemId = schedulingPosture.workItemId,
        incarnation = identity.incarnation,
        lifecycleAttachment = "supervision_attached",
        directSupervisorAgentId = directSupervisorAgentId,
        rootSupervisorAgentId = rootId,
        latestBrief = latestBrief?.let {
            HolonLatestBrief(it.briefId, it.createdAt, it.preview, it.createdEventSeq?.toLong())
        },
    )
