@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package run.holon.android.app

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import run.holon.android.sdk.AgentSummary
import run.holon.android.sdk.HolonAcpModelView
import run.holon.android.sdk.HolonModelOption

private sealed interface ModelPickerStep {
    data object ListModels : ModelPickerStep
    data class Configure(val model: String, val effort: String?) : ModelPickerStep
}

/**
 * Two-step model picker: model list, then a configuration page with reasoning effort.
 * Keeping the primary action on a fixed bottom bar and the body in one LazyColumn means
 * the sheet never relies on clipped, off-screen controls.
 */
@Composable
internal fun ModelPickerSheet(
    state: HolonUiState,
    onDismiss: () -> Unit,
    onRefresh: () -> Unit,
    onSelect: (String, String?) -> Unit,
    onAuto: () -> Unit,
    onAcpRefresh: () -> Unit = {},
    onAcpModelSelect: (String?) -> Unit = {},
    onAcpThinkingSelect: (String?) -> Unit = {},
) {
    val agent = state.selectedAgent ?: return
    var search by remember(agent.id) { mutableStateOf("") }
    var showAll by remember(agent.id) { mutableStateOf(false) }
    var step by remember(agent.id) { mutableStateOf<ModelPickerStep>(ModelPickerStep.ListModels) }
    val options = state.modelCatalog?.options.orEmpty()
    val pickerOptions = modelPickerOptions(options, agent.effectiveModel)
    val common = commonModelOptions(pickerOptions, state.agents, agent.effectiveModel)
    val visibleOptions = if (search.isNotBlank()) pickerOptions.filter { it.model.contains(search, true) || it.displayName.contains(search, true) }
        else if (showAll || common.isEmpty()) pickerOptions else common
    val configuring = (step as? ModelPickerStep.Configure)?.let { current ->
        pickerOptions.firstOrNull { it.model == current.model }?.let { current to it }
    }
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
    ) {
        Column(
            Modifier.fillMaxWidth().fillMaxHeight(0.92f).padding(horizontal = 20.dp).navigationBarsPadding().imePadding(),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            val acp = agent.acpModel
            if (acp != null) {
                AcpModelStep(
                    state = state,
                    agent = agent,
                    acp = acp,
                    onRefresh = onAcpRefresh,
                    onModelSelect = onAcpModelSelect,
                    onThinkingSelect = onAcpThinkingSelect,
                )
            } else if (configuring != null) {
                ModelStepConfiguration(
                    state = state,
                    agent = agent,
                    option = configuring.second,
                    effort = configuring.first.effort,
                    onEffortChange = { effort -> step = configuring.first.copy(effort = effort) },
                    onBack = { step = ModelPickerStep.ListModels },
                    onApply = {
                        onSelect(configuring.second.model, configuring.first.effort)
                        step = ModelPickerStep.ListModels
                    },
                )
            } else {
                ModelStepList(
                    state = state,
                    agent = agent,
                    search = search,
                    onSearchChange = { search = it },
                    showAll = showAll,
                    onShowAllChange = { showAll = it },
                    visibleOptions = visibleOptions,
                    catalogCount = options.size,
                    pickerCount = pickerOptions.size,
                    commonCount = common.size,
                    onRefresh = onRefresh,
                    onAuto = onAuto,
                    onPick = { option ->
                        if (modelPickerNeedsEffortStep(option)) {
                            step = ModelPickerStep.Configure(option.model, initialModelEffort(agent, option.model, option))
                        } else {
                            onSelect(option.model, null)
                            step = ModelPickerStep.ListModels
                        }
                    },
                )
            }
        }
    }
}

@Composable
private fun ColumnScope.AcpModelStep(
    state: HolonUiState,
    agent: AgentSummary,
    acp: HolonAcpModelView,
    onRefresh: () -> Unit,
    onModelSelect: (String?) -> Unit,
    onThinkingSelect: (String?) -> Unit,
) {
    val primaryId = acpPrimaryModelId(acp)
    val pendingId = acpPendingModelId(acp)
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(ui("ACP 模型"), style = MaterialTheme.typography.titleLarge)
            Text(
                ui("当前生效：") + (primaryId?.let { acpChoiceName(acp, it) } ?: ui("默认")),
                style = MaterialTheme.typography.bodySmall,
            )
            if (pendingId != null) {
                Text(
                    acpPendingModelText(acp, pendingId),
                    style = MaterialTheme.typography.bodySmall,
                    color = if (acp.modelAttempt == "failed") MaterialTheme.colorScheme.error else LocalContentColor.current,
                )
            }
        }
        IconButton(onClick = onRefresh, enabled = !state.modelBusy && state.online && acp.canRefreshChoices) {
            Icon(Icons.Default.Refresh, contentDescription = ui("刷新 ACP 选项"))
        }
    }
    acp.modelFailure?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    acp.thinkingFailure?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    if (state.modelBusy) LinearProgressIndicator(Modifier.fillMaxWidth())
    Text(ui("模型"), style = MaterialTheme.typography.titleSmall)
    LazyColumn(
        Modifier.fillMaxWidth().weight(1f, fill = false),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        val selectedModelId = acpSelectedModelId(acp)
        item(key = "acp-model-default") {
            AcpChoiceRow(
                name = ui("默认"),
                selected = selectedModelId == null,
                enabled = !state.modelBusy && state.online,
                onClick = { onModelSelect(null) },
            )
        }
        items(acp.choices, key = { "acp-model-${it.id}" }) { choice ->
            AcpChoiceRow(
                name = choice.name.ifBlank { choice.id },
                selected = selectedModelId == choice.id,
                enabled = !state.modelBusy && state.online,
                onClick = { onModelSelect(choice.id) },
            )
        }
    }
    Text(ui("思考级别"), style = MaterialTheme.typography.titleSmall)
    LazyColumn(
        Modifier.fillMaxWidth().weight(1f, fill = false),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        val selectedThinkingLevel = acpSelectedThinkingLevel(acp)
        item(key = "acp-thinking-default") {
            AcpChoiceRow(
                name = ui("默认"),
                selected = selectedThinkingLevel == null,
                enabled = !state.modelBusy && state.online,
                onClick = { onThinkingSelect(null) },
            )
        }
        items(acp.thinkingChoices, key = { "acp-thinking-${it.value}" }) { choice ->
            AcpChoiceRow(
                name = choice.name.ifBlank { choice.value },
                selected = selectedThinkingLevel == choice.value,
                enabled = !state.modelBusy && state.online,
                onClick = { onThinkingSelect(choice.value) },
            )
        }
    }
    Text(
        ui("更改保存到此 Agent；运行中的任务不会被切换，下一轮会使用新设置。"),
        style = MaterialTheme.typography.bodySmall,
    )
}

@Composable
private fun AcpChoiceRow(
    name: String,
    selected: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().clickable(enabled = enabled, role = Role.RadioButton, onClick = onClick).padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        RadioButton(selected = selected, onClick = onClick, enabled = enabled)
        Text(name, modifier = Modifier.padding(start = 8.dp))
    }
}

@Composable
private fun ColumnScope.ModelStepList(
    state: HolonUiState,
    agent: AgentSummary,
    search: String,
    onSearchChange: (String) -> Unit,
    showAll: Boolean,
    onShowAllChange: (Boolean) -> Unit,
    visibleOptions: List<HolonModelOption>,
    catalogCount: Int,
    pickerCount: Int,
    commonCount: Int,
    onRefresh: () -> Unit,
    onAuto: () -> Unit,
    onPick: (HolonModelOption) -> Unit,
) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(ui("选择模型"), style = MaterialTheme.typography.titleLarge)
            Text(ui("当前生效：") + agent.effectiveModel, style = MaterialTheme.typography.bodySmall)
            Text(
                if (agent.modelSource == "agent_override") ui("Agent 自定义")
                else ui("Auto · 运行时默认"),
                style = MaterialTheme.typography.bodySmall,
            )
        }
        IconButton(onClick = onRefresh, enabled = !state.modelBusy && state.online) {
            Icon(Icons.Default.Refresh, contentDescription = ui("刷新模型"))
        }
    }
    state.modelError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    if (state.modelBusy) LinearProgressIndicator(Modifier.fillMaxWidth())
    OutlinedButton(
        onClick = onAuto,
        enabled = !state.modelBusy && state.online,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Text(ui("Auto · 恢复运行时默认"))
    }
    OutlinedTextField(
        value = search,
        onValueChange = onSearchChange,
        label = { Text(ui("搜索模型")) },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )
    if (catalogCount == 0 && !state.modelBusy) {
        Text(ui("暂无模型目录，请刷新后重试"), style = MaterialTheme.typography.bodySmall)
    }
    if (catalogCount > 0 && pickerCount == 0 && !state.modelBusy) {
        Text(ui("暂无可用模型，请配置凭证后刷新"), style = MaterialTheme.typography.bodySmall)
    }
    if (search.isBlank() && commonCount > 0) Row(verticalAlignment = Alignment.CenterVertically) {
        Text(ui(if (showAll) "全部模型" else "常用模型"), style = MaterialTheme.typography.titleSmall, modifier = Modifier.weight(1f))
        TextButton(onClick = { onShowAllChange(!showAll) }) { Text(ui(if (showAll) "仅显示常用" else "查看全部")) }
    }
    LazyColumn(
        Modifier.fillMaxWidth().weight(1f),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        items(visibleOptions, key = { it.model }) { option ->
            OutlinedButton(
                onClick = { onPick(option) },
                enabled = option.available && state.online && !state.modelBusy,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f), horizontalAlignment = Alignment.Start) {
                        Text(option.displayName)
                        Text(option.model, style = MaterialTheme.typography.bodySmall)
                        if (!option.available) {
                            Text(option.unavailableReason ?: ui("当前不可用"), style = MaterialTheme.typography.bodySmall)
                        }
                    }
                    if (modelPickerNeedsEffortStep(option)) {
                        Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, contentDescription = null)
                    }
                }
            }
        }
    }
}

@Composable
private fun ColumnScope.ModelStepConfiguration(
    state: HolonUiState,
    agent: AgentSummary,
    option: HolonModelOption,
    effort: String?,
    onEffortChange: (String?) -> Unit,
    onBack: () -> Unit,
    onApply: () -> Unit,
) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = ui("返回模型列表")) }
        Column(Modifier.weight(1f)) {
            Text(option.displayName, style = MaterialTheme.typography.titleLarge)
            Text(option.model, style = MaterialTheme.typography.bodySmall)
        }
    }
    state.modelError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    if (state.modelBusy) LinearProgressIndicator(Modifier.fillMaxWidth())
    Text(ui("当前生效：") + agent.effectiveModel, style = MaterialTheme.typography.bodySmall)
    Text(ui("选择思考级别"), style = MaterialTheme.typography.titleSmall)
    val choices = modelPickerEffortChoices(option)
    val enabled = state.online && !state.modelBusy
    LazyColumn(
        Modifier.fillMaxWidth().weight(1f),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        items(choices, key = { it ?: "" }) { value ->
            Row(
                Modifier.fillMaxWidth().clickable(enabled = enabled, role = Role.RadioButton) { onEffortChange(value) }.padding(vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                RadioButton(selected = effort == value, onClick = { onEffortChange(value) }, enabled = enabled)
                Text(value ?: ui("默认"), modifier = Modifier.padding(start = 8.dp))
            }
        }
    }
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(onClick = onApply, enabled = enabled, modifier = Modifier.fillMaxWidth()) {
            Text(ui("应用到此 Agent"))
        }
        Text(
            ui("模型更改保存到此 Agent；运行中的任务不会被切换。"),
            style = MaterialTheme.typography.bodySmall,
        )
    }
}
