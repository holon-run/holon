package run.holon.android.app

import kotlin.test.*
import run.holon.android.sdk.*

class AgentModelDisplayTest {
    private val choices = listOf(
        HolonAcpModelChoice("gemini-4-carbon", "Gemini Carbon"),
        HolonAcpModelChoice("gemini-4-neon", "Gemini Neon"),
    )

    private fun acp(
        currentModel: String? = null,
        requestedModel: String? = null,
        lastConfirmedModel: String? = null,
        attempt: String? = null,
        currentThinkingLevel: String? = null,
        requestedThinkingLevel: String? = null,
        lastConfirmedThinkingLevel: String? = null,
    ) = HolonAcpModelView(
        currentModel = currentModel,
        requestedModel = requestedModel,
        choices = choices,
        currentThinkingLevel = currentThinkingLevel,
        requestedThinkingLevel = requestedThinkingLevel,
        thinkingChoices = emptyList(),
        lastConfirmedModel = lastConfirmedModel,
        lastConfirmedThinkingLevel = lastConfirmedThinkingLevel,
        modelAttempt = attempt,
    )

    private fun agent(
        acp: HolonAcpModelView?,
        model: String = "openai-codex@default/gpt-6.3-astra",
        source: String = "runtime_default",
    ) = AgentSummary(
        id = "holon-carbon",
        displayName = "Carbon",
        isDefault = false,
        registryStatus = "active",
        runtimeStatus = "running",
        effectiveModel = model,
        modelSource = source,
        acpModel = acp,
        pending = 0,
        currentRunId = null,
    )

    @Test fun `independent ACP agent shows confirmed model choice instead of stale native model`() {
        // holon-carbon snapshot shape: current_model stays null until a live session attaches.
        val acp = acp(requestedModel = "gemini-4-carbon", lastConfirmedModel = "gemini-4-carbon", attempt = "pending")
        assertEquals("Gemini Carbon", agentModelChipLabel(agent(acp), { it }))
        assertEquals("Gemini Carbon", agentModelChipLabel(agent(acp, source = "agent_override"), { it }))
    }

    @Test fun `attached ACP session prefers live current model`() {
        val acp = acp(currentModel = "gemini-4-neon", lastConfirmedModel = "gemini-4-carbon")
        assertEquals("Gemini Neon", acpModelLabel(acp, { it }))
    }

    @Test fun `pending and failed ACP switch requests are distinguished`() {
        val pending = acp(currentModel = "gemini-4-carbon", requestedModel = "gemini-4-neon", attempt = "pending")
        assertEquals("Gemini Carbon（下一轮：Gemini Neon）", acpModelLabel(pending, { it }))
        val failed = pending.copy(modelAttempt = "failed")
        assertEquals("Gemini Carbon（切换失败：Gemini Neon）", acpModelLabel(failed, { it }))
        assertEquals("gemini-4-neon", acpPendingModelId(pending))
        assertEquals("下一轮生效：Gemini Neon", acpPendingModelText(pending, "gemini-4-neon", { it }))
        assertEquals("切换失败：Gemini Neon", acpPendingModelText(failed, "gemini-4-neon", { it }))
        assertNull(acpPendingModelId(acp(currentModel = "gemini-4-carbon", requestedModel = "gemini-4-carbon", lastConfirmedModel = "gemini-4-carbon")))
    }

    @Test fun `switch requested before any confirmation reports its attempt state`() {
        assertEquals("Gemini Neon（待生效）", acpModelLabel(acp(requestedModel = "gemini-4-neon", attempt = "pending"), { it }))
        assertEquals("切换失败：Gemini Neon", acpModelLabel(acp(requestedModel = "gemini-4-neon", attempt = "failed"), { it }))
        assertEquals("Gemini Neon", acpModelLabel(acp(requestedModel = "gemini-4-neon", attempt = "confirmed"), { it }))
        assertEquals("gemini-5（待生效）", acpModelLabel(acp(requestedModel = "gemini-5", attempt = "pending"), { it }))
    }

    @Test fun `ACP agent without model report shows harness default`() {
        assertEquals("Harness 默认", acpModelLabel(acp(), { it }))
        assertEquals("Harness 默认", agentModelChipLabel(agent(acp()), { it }))
    }

    @Test fun `native agents keep existing composer label rules`() {
        assertEquals("Auto · 运行时默认", agentModelChipLabel(agent(null), { it }))
        assertEquals("provider@model", agentModelChipLabel(agent(null, model = "provider@model", source = "agent_override"), { it }))
    }

    @Test fun `picker selection falls back to last confirmed model and thinking level`() {
        val acp = acp(lastConfirmedModel = "gemini-4-carbon", lastConfirmedThinkingLevel = "high")
        assertEquals("gemini-4-carbon", acpSelectedModelId(acp))
        assertEquals("high", acpSelectedThinkingLevel(acp))
        assertEquals("gemini-4-neon", acpSelectedModelId(acp.copy(requestedModel = "gemini-4-neon")))
        assertEquals("low", acpSelectedThinkingLevel(acp.copy(requestedThinkingLevel = "low")))
        assertNull(acpSelectedModelId(acp()))
        assertNull(acpSelectedThinkingLevel(acp()))
    }
}
