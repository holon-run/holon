package run.holon.android.app

import run.holon.android.sdk.AgentSummary
import run.holon.android.sdk.HolonAcpModelView

/**
 * Composer model chip label. ACP agents carry their live model in `runtime_model.acp`;
 * the legacy native `model` projection can still hold a stale value, for example on an
 * independent agent that was created before it switched to an ACP driver.
 */
internal fun agentModelChipLabel(agent: AgentSummary, text: (String) -> String = ::ui): String {
    val acp = agent.acpModel
    if (acp != null) return acpModelLabel(acp, text)
    return if (agent.modelSource == "agent_override") agent.effectiveModel else text("Auto · 运行时默认")
}

/** Active ACP model id: the live session model, else the last confirmed one. */
internal fun acpPrimaryModelId(acp: HolonAcpModelView): String? = acp.currentModel ?: acp.lastConfirmedModel

internal fun acpChoiceName(acp: HolonAcpModelView, id: String): String =
    acp.choices.firstOrNull { it.id == id }?.name?.takeIf(String::isNotBlank) ?: id

/** ACP model label, mirroring Web `formatAgentModelDisplay`. */
internal fun acpModelLabel(acp: HolonAcpModelView, text: (String) -> String = ::ui): String {
    val primaryId = acpPrimaryModelId(acp)
    val requestedId = acp.requestedModel
    if (primaryId != null) {
        val primary = acpChoiceName(acp, primaryId)
        if (requestedId == null || requestedId == primaryId) return primary
        val requested = acpChoiceName(acp, requestedId)
        return text(
            if (acp.modelAttempt == "failed") "$primary（切换失败：$requested）"
            else "$primary（下一轮：$requested）",
        )
    }
    if (requestedId != null) {
        val requested = acpChoiceName(acp, requestedId)
        return when (acp.modelAttempt) {
            "failed" -> text("切换失败：") + requested
            "pending" -> text("$requested（待生效）")
            else -> requested
        }
    }
    return text("Harness 默认")
}

/** Selected ACP model id for the picker list; null selects the harness default row. */
internal fun acpSelectedModelId(acp: HolonAcpModelView): String? =
    acp.requestedModel ?: acp.currentModel ?: acp.lastConfirmedModel

internal fun acpSelectedThinkingLevel(acp: HolonAcpModelView): String? =
    acp.requestedThinkingLevel ?: acp.currentThinkingLevel ?: acp.lastConfirmedThinkingLevel

/** Whether the picker header should report a pending or failed switch request. */
internal fun acpPendingModelId(acp: HolonAcpModelView): String? =
    acp.requestedModel?.takeIf { it != acpPrimaryModelId(acp) }

/** Header text for a pending or failed ACP model switch. */
internal fun acpPendingModelText(acp: HolonAcpModelView, requestedId: String, text: (String) -> String = ::ui): String {
    val requested = acpChoiceName(acp, requestedId)
    val prefix = if (acp.modelAttempt == "failed") text("切换失败：") else text("下一轮生效：")
    return prefix + requested
}
