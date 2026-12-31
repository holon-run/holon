package run.holon.android.app

import java.util.Locale

internal data class AgentCompletion(
    val start: Int,
    val end: Int,
    val query: String,
)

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
    if (fencedMarkdownBlock(before) || inlineCodeSpan(before)) return null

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

private fun inlineCodeSpan(value: String): Boolean {
    val line = value.substringAfterLast('\n')
    return Regex("`+").findAll(line).sumOf { it.value.length } % 2 == 1
}
