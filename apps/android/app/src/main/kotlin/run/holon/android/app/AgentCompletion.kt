package run.holon.android.app

import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import java.util.Locale
import run.holon.android.sdk.AgentSummary

internal data class AgentCompletion(
    val start: Int,
    val end: Int,
    val query: String,
)

internal data class AgentCompletionState(
    val match: AgentCompletion?,
    val identity: String?,
    val visibleOptions: List<AgentSummary>,
) {
    fun activeOption(index: Int): AgentSummary? =
        visibleOptions.getOrNull(index.coerceIn(0, (visibleOptions.size - 1).coerceAtLeast(0)))
}

internal enum class AgentCompletionKey {
    Down,
    Up,
    Escape,
    Enter,
    Tab,
    Other,
}

internal sealed interface AgentCompletionKeyEffect {
    data object Ignore : AgentCompletionKeyEffect
    data class MoveSelection(val index: Int) : AgentCompletionKeyEffect
    data class Dismiss(val identity: String?) : AgentCompletionKeyEffect
    data class Accept(val value: TextFieldValue?) : AgentCompletionKeyEffect
}

internal const val maxAgentCompletionOptions = 8

internal fun agentCompletionIndexAfterMove(index: Int, direction: Int, size: Int): Int {
    if (size <= 0) return 0
    return Math.floorMod(index + direction, size)
}

internal fun agentCompletionIdentity(text: String, cursor: Int): String =
    "$text\u0000$cursor"

internal fun filterAgentCompletionOptions(
    agents: List<AgentSummary>,
    query: String,
    limit: Int = maxAgentCompletionOptions,
): List<AgentSummary> {
    val normalizedQuery = query.lowercase(Locale.ROOT)
    return agents
        .filter { agent ->
            agent.id.lowercase(Locale.ROOT).contains(normalizedQuery) ||
                agent.displayName.lowercase(Locale.ROOT).contains(normalizedQuery)
        }
        .take(limit)
}

internal fun resolveAgentCompletion(
    editor: TextFieldValue,
    agents: List<AgentSummary>,
    dismissedIdentity: String?,
): AgentCompletionState {
    val completion =
        if (editor.composition != null || !editor.selection.collapsed) {
            null
        } else {
            agentCompletionAt(editor.text, editor.selection.end)
        }
    val identity = completion?.let { agentCompletionIdentity(editor.text, editor.selection.end) }
    val activeCompletion = if (identity != null && identity == dismissedIdentity) null else completion
    val visibleOptions = activeCompletion?.let { filterAgentCompletionOptions(agents, it.query) }.orEmpty()
    return AgentCompletionState(
        match = activeCompletion,
        identity = identity,
        visibleOptions = visibleOptions,
    )
}

internal fun acceptAgentCompletion(
    editor: TextFieldValue,
    match: AgentCompletion?,
    agentId: String,
): TextFieldValue? {
    val completion = match ?: return null
    if (editor.composition != null || !editor.selection.collapsed || editor.selection.end != completion.end) {
        return null
    }
    if (completion.start !in 0..completion.end || completion.end > editor.text.length) {
        return null
    }
    val replacement = "@agent:$agentId"
    val text = editor.text.replaceRange(completion.start, completion.end, replacement)
    return TextFieldValue(text, TextRange(completion.start + replacement.length))
}

internal fun handleAgentCompletionKey(
    key: AgentCompletionKey,
    isKeyDown: Boolean,
    hasModifiers: Boolean,
    editor: TextFieldValue,
    state: AgentCompletionState,
    activeIndex: Int,
): AgentCompletionKeyEffect {
    if (!isKeyDown || state.visibleOptions.isEmpty() || hasModifiers) {
        return AgentCompletionKeyEffect.Ignore
    }
    return when (key) {
        AgentCompletionKey.Down ->
            AgentCompletionKeyEffect.MoveSelection(
                agentCompletionIndexAfterMove(activeIndex, 1, state.visibleOptions.size),
            )
        AgentCompletionKey.Up ->
            AgentCompletionKeyEffect.MoveSelection(
                agentCompletionIndexAfterMove(activeIndex, -1, state.visibleOptions.size),
            )
        AgentCompletionKey.Escape ->
            AgentCompletionKeyEffect.Dismiss(state.identity)
        AgentCompletionKey.Enter, AgentCompletionKey.Tab ->
            AgentCompletionKeyEffect.Accept(
                state.activeOption(activeIndex)?.let { option ->
                    acceptAgentCompletion(editor, state.match, option.id)
                },
            )
        AgentCompletionKey.Other -> AgentCompletionKeyEffect.Ignore
    }
}

/**
 * Finds the agent completion range immediately before the caret.
 *
 * This mirrors the web composer: only a standalone @ token is completed, and
 * Markdown code spans/fenced blocks are left untouched.
 */
internal fun agentCompletionAt(value: String, end: Int): AgentCompletion? {
    if (end !in 0..value.length) return null
    val before = value.substring(0, end)
    val at = before.lastIndexOf('@')
    if (at < 0) return null
    if (at > 0 && !isAgentTokenBoundary(before[at - 1])) return null

    val query = before.substring(at + 1)
    if (!query.all(::isAgentQueryCharacter)) return null
    if (fencedMarkdownBlock(before) || inlineCodeSpan(value, at)) return null

    return AgentCompletion(
        start = at,
        end = end,
        query = query.lowercase(Locale.ROOT),
    )
}

private fun isAgentTokenBoundary(value: Char): Boolean =
    value.isWhitespace() ||
        value in "([{，。！？：、（" ||
        Character.UnicodeScript.of(value.code) == Character.UnicodeScript.HAN

private fun isAgentQueryCharacter(value: Char): Boolean =
    value == '_' ||
        value == '-' ||
        value == '.' ||
        Character.isLetterOrDigit(value) ||
        Character.getType(value.code) == Character.NON_SPACING_MARK.toInt() ||
        Character.getType(value.code) == Character.COMBINING_SPACING_MARK.toInt() ||
        Character.getType(value.code) == Character.ENCLOSING_MARK.toInt()

private fun fencedMarkdownBlock(value: String): Boolean =
    value.lineSequence().count { line ->
        val trimmed = line.trimStart()
        trimmed.startsWith("```") || trimmed.startsWith("~~~")
    } % 2 == 1

private fun inlineCodeSpan(value: String, target: Int): Boolean {
    val lineStart = value.lastIndexOf('\n', (target - 1).coerceAtLeast(0)) + 1
    val lineEnd = value.indexOf('\n', target).let { if (it < 0) value.length else it }
    var cursor = lineStart
    while (cursor < lineEnd) {
        if (value[cursor] != '`') {
            cursor += 1
            continue
        }

        val openingStart = cursor
        while (cursor < lineEnd && value[cursor] == '`') cursor += 1
        val delimiterLength = cursor - openingStart
        var search = cursor
        while (search < lineEnd) {
            if (value[search] != '`') {
                search += 1
                continue
            }
            val closingStart = search
            while (search < lineEnd && value[search] == '`') search += 1
            if (search - closingStart == delimiterLength) {
                if (target > cursor && target < closingStart) return true
                if (target > search) {
                    cursor = search
                    break
                }
                return false
            }
        }
    }
    return false
}
