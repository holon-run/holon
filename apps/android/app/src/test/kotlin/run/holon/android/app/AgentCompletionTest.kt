package run.holon.android.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class AgentCompletionTest {
    @Test
    fun `finds standalone agent token and lowercases query`() {
        val value = "参考：@界面"
        assertEquals(
            AgentCompletion(start = 3, end = value.length, query = "界面"),
            agentCompletionAt(value, value.length),
        )
    }

    @Test
    fun `ignores text after caret and invalid boundaries`() {
        val prefix = "👍 参考："
        val end = prefix.length + "@界面".length
        assertEquals(
            AgentCompletion(start = prefix.length, end = end, query = "界面"),
            agentCompletionAt("${prefix}@界面，核对", end),
        )
        listOf("me@web", "@@web", "https://example.test/@web", "hello @web ").forEach {
            assertNull(agentCompletionAt(it, it.length))
        }
    }

    @Test
    fun `ignores markdown code spans and fenced blocks`() {
        listOf("`@web", "```ts\n@web", "~~~\n@web").forEach {
            assertNull(agentCompletionAt(it, it.length))
        }
        val value = "前文 `@界面` 后 @web"
        assertEquals("web", agentCompletionAt(value, value.length)?.query)
    }

    @Test
    fun `matches multi-backtick delimiters and rejects completion inside closed span`() {
        val value = "`` @web ``"
        assertNull(agentCompletionAt(value, value.indexOf("@web") + 4))
        assertNull(agentCompletionAt("```` `` @web `` ````", 13))
    }

    @Test
    fun `continues scanning after an earlier inline code span`() {
        val value = "前 `x` 后 `` @web ``"
        assertNull(agentCompletionAt(value, value.indexOf("@web") + 4))

        val afterSecondSpan = "$value @api"
        assertEquals("api", agentCompletionAt(afterSecondSpan, afterSecondSpan.length)?.query)
    }

    @Test
    fun `navigation wraps within the rendered candidate range`() {
        assertEquals(7, agentCompletionIndexAfterMove(0, -1, maxAgentCompletionOptions))
        assertEquals(0, agentCompletionIndexAfterMove(7, 1, maxAgentCompletionOptions))
        assertEquals(0, agentCompletionIndexAfterMove(0, -1, 0))
    }
}
