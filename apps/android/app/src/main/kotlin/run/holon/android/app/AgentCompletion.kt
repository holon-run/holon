package run.holon.android.app

import java.util.Locale

internal data class AgentCompletion(
    val start: Int,
    val end: Int,
    val query: String,
)

internal const val maxAgentCompletionOptions = 8

internal fun agentCompletionIndexAfterMove(index: Int, direction: Int, size: Int): Int {
    if (size <= 0) return 0
    return Math.floorMod(index + direction, size)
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
