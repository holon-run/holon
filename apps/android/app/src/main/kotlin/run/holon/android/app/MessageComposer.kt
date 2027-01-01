@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package run.holon.android.app

import android.graphics.BitmapFactory
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.isAltPressed
import androidx.compose.ui.input.key.isCtrlPressed
import androidx.compose.ui.input.key.isMetaPressed
import androidx.compose.ui.input.key.isShiftPressed
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

@Composable
internal fun MessageComposer(
    draft: String,
    agents: List<run.holon.android.sdk.AgentSummary> = emptyList(),
    attachments: List<StagedAttachment>,
    sending: Boolean,
    staging: Boolean,
    canStop: Boolean,
    stopping: Boolean,
    onDraft: (String) -> Unit,
    onSend: () -> Unit,
    onStop: () -> Unit,
    onRemove: (Int) -> Unit,
    onImage: () -> Unit,
    onFile: () -> Unit,
    onCamera: () -> Unit,
    modelLabel: String? = null,
    onModel: (() -> Unit)? = null,
) {
    var attachmentsOpen by remember { mutableStateOf(false) }
    var expanded by remember { mutableStateOf(false) }
    var confirmStop by remember { mutableStateOf(false) }
    var dismissedCompletionIdentity by rememberSaveable { mutableStateOf<String?>(null) }
    var editor by rememberSaveable(stateSaver = TextFieldValue.Saver) { mutableStateOf(TextFieldValue(draft, TextRange(draft.length))) }
    LaunchedEffect(draft) {
        if (draft != editor.text) editor = TextFieldValue(draft, TextRange(editor.selection.end.coerceAtMost(draft.length)))
    }
    val edit: (TextFieldValue) -> Unit = { value -> editor = value; onDraft(value.text) }
    val completion = remember(editor.text, editor.selection, editor.composition) {
        if (editor.composition != null || !editor.selection.collapsed) null
        else agentCompletionAt(editor.text, editor.selection.end)
    }
    val completionIdentity = completion?.let { "${editor.text}\u0000${editor.selection.end}" }
    val activeCompletion = if (completionIdentity != null && completionIdentity == dismissedCompletionIdentity) null else completion
    val options = remember(activeCompletion, agents) {
        activeCompletion?.let { match ->
            agents.filter { agent ->
                agent.id.lowercase().contains(match.query) ||
                    agent.displayName.lowercase().contains(match.query)
            }
        }.orEmpty()
    }
    val visibleOptions = options.take(maxAgentCompletionOptions)
    var activeCompletionIndex by remember { mutableIntStateOf(0) }
    LaunchedEffect(activeCompletion?.start, activeCompletion?.end, activeCompletion?.query, visibleOptions.joinToString { it.id }) {
        activeCompletionIndex = 0
    }
    val activeOption = visibleOptions.getOrNull(activeCompletionIndex.coerceIn(0, (visibleOptions.size - 1).coerceAtLeast(0)))
    fun acceptAgent(agentId: String) {
        val match = activeCompletion ?: return
        if (!editor.selection.collapsed || editor.selection.end != match.end) return
        val replacement = "@agent:$agentId"
        val text = editor.text.replaceRange(match.start, match.end, replacement)
        edit(TextFieldValue(text, TextRange(match.start + replacement.length)))
    }
    val completionKeys = Modifier.onPreviewKeyEvent { event ->
        if (event.type != KeyEventType.KeyDown || visibleOptions.isEmpty() ||
            event.isShiftPressed || event.isAltPressed || event.isCtrlPressed || event.isMetaPressed
        ) {
            false
        } else {
            when (event.key) {
                Key.DirectionDown -> {
                    activeCompletionIndex = agentCompletionIndexAfterMove(activeCompletionIndex, 1, visibleOptions.size)
                    true
                }
                Key.DirectionUp -> {
                    activeCompletionIndex = agentCompletionIndexAfterMove(activeCompletionIndex, -1, visibleOptions.size)
                    true
                }
                Key.Escape -> {
                    dismissedCompletionIdentity = completionIdentity
                    true
                }
                Key.Enter, Key.Tab -> {
                    activeOption?.let { acceptAgent(it.id) }
                    true
                }
                else -> false
            }
        }
    }
    Surface(color = MaterialTheme.colorScheme.background) {
        Column(Modifier.fillMaxWidth().navigationBarsPadding().padding(horizontal = 12.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            if (staging) LinearProgressIndicator(Modifier.fillMaxWidth())
            if (attachments.isNotEmpty()) Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                attachments.forEachIndexed { index, attachment ->
                    Surface(shape = RoundedCornerShape(10.dp), border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)) {
                        Row(Modifier.padding(start = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                            AttachmentThumbnail(attachment)
                            Column(Modifier.widthIn(max = 160.dp).padding(horizontal = 8.dp)) {
                                Text(attachment.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall)
                                Text(readerFileSize(attachment.size), style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                            IconButton(onClick = { onRemove(index) }, enabled = !sending && !staging) { Icon(Icons.Default.Close, ui("移除 ${attachment.name}"), Modifier.size(18.dp)) }
                        }
                    }
                }
            }
            if (canStop || draft.length > 160 || '\n' in draft) Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                if (canStop) {
                    TextButton(onClick = { confirmStop = true }, enabled = !stopping, modifier = Modifier.weight(1f, fill = false).heightIn(min = 48.dp)) {
                        Text(ui(if (stopping) "正在停止本轮…" else "停止本轮"), maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                } else Spacer(Modifier.weight(1f))
                if (draft.length > 160 || '\n' in draft) IconButton(onClick = { expanded = true }, modifier = Modifier.size(48.dp)) { Icon(Icons.Default.OpenInFull, ui("展开编辑"), Modifier.size(18.dp)) }
            }
            if (visibleOptions.isNotEmpty()) {
                Surface(
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                    color = MaterialTheme.colorScheme.surface,
                    tonalElevation = 2.dp,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(Modifier.padding(vertical = 4.dp)) {
                        visibleOptions.forEachIndexed { index, agent ->
                            val selected = index == activeCompletionIndex
                            Row(
                                Modifier
                                    .fillMaxWidth()
                                    .clickable { acceptAgent(agent.id) }
                                    .semantics { contentDescription = "${agent.id} ${agent.displayName}" }
                                    .padding(horizontal = 14.dp, vertical = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(agent.id, fontWeight = if (selected) FontWeight.Bold else null)
                                if (agent.displayName.isNotBlank() && agent.displayName != agent.id) {
                                    Spacer(Modifier.width(8.dp))
                                    Text(
                                        agent.displayName,
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                        }
                    }
                }
            }
            Surface(shape = RoundedCornerShape(20.dp), border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant), color = MaterialTheme.colorScheme.surface) {
                Column(Modifier.fillMaxWidth().padding(4.dp)) {
                    BasicTextField(
                        value = editor,
                        onValueChange = edit,
                        enabled = !sending,
                        textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
                        cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                        minLines = 1,
                        maxLines = 5,
                        modifier = Modifier.fillMaxWidth().then(completionKeys).padding(horizontal = 12.dp, vertical = 10.dp),
                        decorationBox = { inner ->
                            Box {
                                if (draft.isEmpty()) Text(ui("给 Agent 发送消息…"), style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                inner()
                            }
                        },
                    )
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                        IconButton(onClick = { attachmentsOpen = true }, enabled = !sending && !staging, modifier = Modifier.size(48.dp)) {
                            Icon(Icons.Default.Add, ui("添加附件"))
                        }
                        if (onModel != null && modelLabel != null) {
                            TextButton(
                                onClick = onModel,
                                modifier = Modifier.weight(1f).heightIn(min = 48.dp).semantics { contentDescription = ui("选择模型") },
                                contentPadding = PaddingValues(horizontal = 8.dp),
                                colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onSurfaceVariant),
                            ) {
                                Text(modelLabel, modifier = Modifier.weight(1f), style = MaterialTheme.typography.labelMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                Spacer(Modifier.width(4.dp))
                                Icon(Icons.Default.ExpandMore, contentDescription = null, modifier = Modifier.size(16.dp))
                            }
                        } else {
                            Spacer(Modifier.weight(1f))
                        }
                        FilledIconButton(onClick = onSend, enabled = !sending && !staging && (draft.isNotBlank() || attachments.isNotEmpty()), modifier = Modifier.size(48.dp)) {
                            if (sending) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                            else Icon(Icons.AutoMirrored.Filled.Send, ui("发送"), Modifier.size(20.dp))
                        }
                    }
                }
            }
        }
    }
    if (attachmentsOpen) ModalBottomSheet(onDismissRequest = { attachmentsOpen = false }) {
        Text(ui("添加附件"), style = MaterialTheme.typography.titleLarge, modifier = Modifier.padding(16.dp))
        listOf(Triple(ui("从相册选择"), Icons.Default.PhotoLibrary, onImage), Triple(ui("拍照"), Icons.Default.PhotoCamera, onCamera), Triple(ui("选择文件"), Icons.Default.AttachFile, onFile)).forEach { (label, icon, action) ->
            ListItem(headlineContent = { Text(label) }, leadingContent = { Icon(icon, null) }, modifier = Modifier.clickable { attachmentsOpen = false; action() })
        }
        Spacer(Modifier.height(16.dp))
    }
    if (confirmStop) AlertDialog(onDismissRequest = { confirmStop = false }, title = { Text(ui("停止本轮？")) }, text = { Text(ui("已完成的结果会保留，当前执行将被中断。")) }, confirmButton = { TextButton(onClick = { confirmStop = false; onStop() }) { Text(ui("停止本轮")) } }, dismissButton = { TextButton(onClick = { confirmStop = false }) { Text(ui("取消")) } })
    if (expanded) Dialog(onDismissRequest = { expanded = false }, properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false)) {
        Surface(Modifier.fillMaxSize()) {
            Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().imePadding()) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    IconButton(onClick = { expanded = false }) { Icon(Icons.Default.Close, ui("收起编辑")) }
                    Text(ui("编辑消息"), modifier = Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                    TextButton(onClick = { expanded = false }) { Text(ui("完成")) }
                }
                OutlinedTextField(value = editor, onValueChange = edit, enabled = !sending, modifier = Modifier.fillMaxSize().padding(12.dp), placeholder = { Text(ui("给 Agent 发送消息…")) })
            }
        }
    }
}

@Composable
private fun AttachmentThumbnail(attachment: StagedAttachment) {
    val bitmap by produceState<android.graphics.Bitmap?>(null, attachment.localPath) {
        if (attachment.kind == "image") value = withContext(Dispatchers.IO) {
            runCatching {
                val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeFile(attachment.localPath, bounds)
                val options = BitmapFactory.Options().apply {
                    inSampleSize = 1
                    while (bounds.outWidth / inSampleSize > 192 || bounds.outHeight / inSampleSize > 192) inSampleSize *= 2
                }
                BitmapFactory.decodeFile(attachment.localPath, options)
            }.getOrNull()
        }
    }
    if (bitmap != null) Image(bitmap!!.asImageBitmap(), contentDescription = ui("图片"), modifier = Modifier.size(40.dp), contentScale = ContentScale.Crop)
    else Icon(if (attachment.kind == "image") Icons.Default.Image else Icons.Default.AttachFile, null, Modifier.size(24.dp))
}
