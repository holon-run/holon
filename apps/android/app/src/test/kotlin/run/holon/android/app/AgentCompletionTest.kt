package run.holon.android.app

import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import run.holon.android.sdk.AgentSummary

class AgentCompletionTest {
    private fun agent(id: String, displayName: String = id): AgentSummary =
        AgentSummary(
            id = id,
            displayName = displayName,
            isDefault = false,
            registryStatus = "active",
            runtimeStatus = "awake_idle",
            effectiveModel = "test",
            pending = 0,
            currentRunId = null,
        )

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

    @Test
    fun `filters by case-insensitive id or displayName preserves order on empty query and caps at 8`() {
        val roster = listOf(
            agent("zeta-core", "Core Runtime"),
            agent("alpha-qa", "质量验收"),
            agent("beta-ui", "Release Guardian"),
            agent("agent-04", "Worker 04"),
            agent("agent-05", "Worker 05"),
            agent("agent-06", "Worker 06"),
            agent("agent-07", "Worker 07"),
            agent("agent-08", "Worker 08"),
            agent("agent-09", "Worker 09"),
            agent("agent-10", "Worker 10"),
        )

        val emptyQueryState = resolveAgentCompletion(
            editor = TextFieldValue("@", TextRange(1)),
            agents = roster,
            dismissedIdentity = null,
        )
        assertEquals(
            roster.take(maxAgentCompletionOptions).map { it.id },
            emptyQueryState.visibleOptions.map { it.id },
        )

        val idMatch = resolveAgentCompletion(
            editor = TextFieldValue("Ping @ZETA", TextRange("Ping @ZETA".length)),
            agents = roster,
            dismissedIdentity = null,
        )
        assertEquals(listOf("zeta-core"), idMatch.visibleOptions.map { it.id })

        val displayNameOnlyMatch = resolveAgentCompletion(
            editor = TextFieldValue("Ask @GUARDIAN", TextRange("Ask @GUARDIAN".length)),
            agents = roster,
            dismissedIdentity = null,
        )
        assertEquals(listOf("beta-ui"), displayNameOnlyMatch.visibleOptions.map { it.id })

        val noMatch = resolveAgentCompletion(
            editor = TextFieldValue("Ask @nonexistent", TextRange("Ask @nonexistent".length)),
            agents = roster,
            dismissedIdentity = null,
        )
        assertTrue(noMatch.visibleOptions.isEmpty())

        val tenWorkers = (1..10).map { index -> agent("worker-$index", "Display $index") }
        val cappedState = resolveAgentCompletion(
            editor = TextFieldValue("@worker", TextRange("@worker".length)),
            agents = tenWorkers,
            dismissedIdentity = null,
        )
        assertEquals(maxAgentCompletionOptions, cappedState.visibleOptions.size)
        assertEquals(
            (1..8).map { "worker-$it" },
            cappedState.visibleOptions.map { it.id },
        )
    }

    @Test
    fun `click enter and tab share acceptance logic writing id preserving surrounding text and placing caret`() {
        val roster = listOf(
            agent("holon-tester", "Holon Tester"),
            agent("qa-lead", "质量负责人"),
        )
        val prefix = "请让 "
        val token = "@质量"
        val suffix = " 核对日志"
        val caret = prefix.length + token.length
        val editor = TextFieldValue("$prefix$token$suffix", TextRange(caret))
        val state = resolveAgentCompletion(editor, roster, dismissedIdentity = null)
        assertEquals(listOf("qa-lead"), state.visibleOptions.map { it.id })

        val expected = TextFieldValue(
            text = "请让 @agent:qa-lead 核对日志",
            selection = TextRange(prefix.length + "@agent:qa-lead".length),
        )

        val clickAccepted = acceptAgentCompletion(editor, state.match, state.visibleOptions.single().id)
        val enterEffect = handleAgentCompletionKey(
            key = AgentCompletionKey.Enter,
            isKeyDown = true,
            hasModifiers = false,
            editor = editor,
            state = state,
            activeIndex = 0,
        )
        val tabEffect = handleAgentCompletionKey(
            key = AgentCompletionKey.Tab,
            isKeyDown = true,
            hasModifiers = false,
            editor = editor,
            state = state,
            activeIndex = 0,
        )

        assertEquals(expected, clickAccepted)
        assertEquals(AgentCompletionKeyEffect.Accept(expected), enterEffect)
        assertEquals(AgentCompletionKeyEffect.Accept(expected), tabEffect)
    }

    @Test
    fun `stale cursor or non-collapsed selection does not modify draft on accept`() {
        val roster = listOf(agent("holon-tester", "Holon Tester"))
        val editor = TextFieldValue("Ping @ho later", TextRange(8))
        val state = resolveAgentCompletion(editor, roster, dismissedIdentity = null)

        val staleCursorEditor = editor.copy(selection = TextRange(editor.text.length))
        assertNull(acceptAgentCompletion(staleCursorEditor, state.match, "holon-tester"))

        val nonCollapsedEditor = editor.copy(selection = TextRange(5, 8))
        assertNull(acceptAgentCompletion(nonCollapsedEditor, state.match, "holon-tester"))
    }

    @Test
    fun `arrow keys wrap within visible candidates and enter or tab accepts highlighted item`() {
        val roster = (1..10).map { index -> agent("worker-$index", "Worker $index") }
        val editor = TextFieldValue("@worker", TextRange(7))
        val state = resolveAgentCompletion(editor, roster, dismissedIdentity = null)
        assertEquals(maxAgentCompletionOptions, state.visibleOptions.size)

        val wrapUp = handleAgentCompletionKey(
            key = AgentCompletionKey.Up,
            isKeyDown = true,
            hasModifiers = false,
            editor = editor,
            state = state,
            activeIndex = 0,
        )
        assertEquals(AgentCompletionKeyEffect.MoveSelection(7), wrapUp)

        val wrapDown = handleAgentCompletionKey(
            key = AgentCompletionKey.Down,
            isKeyDown = true,
            hasModifiers = false,
            editor = editor,
            state = state,
            activeIndex = 7,
        )
        assertEquals(AgentCompletionKeyEffect.MoveSelection(0), wrapDown)

        val moveToSecond = handleAgentCompletionKey(
            key = AgentCompletionKey.Down,
            isKeyDown = true,
            hasModifiers = false,
            editor = editor,
            state = state,
            activeIndex = 0,
        ) as AgentCompletionKeyEffect.MoveSelection
        assertEquals(1, moveToSecond.index)

        val accepted = handleAgentCompletionKey(
            key = AgentCompletionKey.Enter,
            isKeyDown = true,
            hasModifiers = false,
            editor = editor,
            state = state,
            activeIndex = moveToSecond.index,
        )
        assertEquals(
            AgentCompletionKeyEffect.Accept(TextFieldValue("@agent:worker-2", TextRange("@agent:worker-2".length))),
            accepted,
        )
    }

    @Test
    fun `keys are not intercepted when options empty modifiers pressed or event is not key down`() {
        val roster = listOf(agent("holon-tester", "Holon Tester"))
        val editor = TextFieldValue("@ho", TextRange(3))
        val populatedState = resolveAgentCompletion(editor, roster, dismissedIdentity = null)
        val emptyState = resolveAgentCompletion(TextFieldValue("@zzz", TextRange(4)), roster, dismissedIdentity = null)

        val keys = listOf(
            AgentCompletionKey.Down,
            AgentCompletionKey.Up,
            AgentCompletionKey.Escape,
            AgentCompletionKey.Enter,
            AgentCompletionKey.Tab,
        )
        keys.forEach { key ->
            assertEquals(
                AgentCompletionKeyEffect.Ignore,
                handleAgentCompletionKey(key, isKeyDown = true, hasModifiers = false, editor, emptyState, 0),
            )
            assertEquals(
                AgentCompletionKeyEffect.Ignore,
                handleAgentCompletionKey(key, isKeyDown = true, hasModifiers = true, editor, populatedState, 0),
            )
            assertEquals(
                AgentCompletionKeyEffect.Ignore,
                handleAgentCompletionKey(key, isKeyDown = false, hasModifiers = false, editor, populatedState, 0),
            )
        }
        assertEquals(
            AgentCompletionKeyEffect.Ignore,
            handleAgentCompletionKey(AgentCompletionKey.Other, isKeyDown = true, hasModifiers = false, editor, populatedState, 0),
        )
    }

    @Test
    fun `escape dismissal stays hidden on recomposition and reopens on query edit or another valid caret`() {
        val roster = listOf(
            agent("alpha-dev", "Alpha Dev"),
            agent("alpha-qa", "Alpha QA"),
            agent("beta-ops", "Beta Ops"),
        )
        val initialEditor = TextFieldValue("@al @be", TextRange(3))
        val openState = resolveAgentCompletion(initialEditor, roster, dismissedIdentity = null)
        assertEquals(listOf("alpha-dev", "alpha-qa"), openState.visibleOptions.map { it.id })

        val dismissEffect = handleAgentCompletionKey(
            key = AgentCompletionKey.Escape,
            isKeyDown = true,
            hasModifiers = false,
            editor = initialEditor,
            state = openState,
            activeIndex = 0,
        )
        assertEquals(AgentCompletionKeyEffect.Dismiss(openState.identity), dismissEffect)
        val dismissedIdentity = (dismissEffect as AgentCompletionKeyEffect.Dismiss).identity

        // Recomposition with identical text and caret keeps the panel dismissed.
        val recomposed = resolveAgentCompletion(initialEditor, roster, dismissedIdentity)
        assertNull(recomposed.match)
        assertTrue(recomposed.visibleOptions.isEmpty())

        // Editing the query produces a new identity and reopens candidates.
        val editedQuery = TextFieldValue("@alp @be", TextRange(4))
        val reopenedByEdit = resolveAgentCompletion(editedQuery, roster, dismissedIdentity)
        assertEquals(listOf("alpha-dev", "alpha-qa"), reopenedByEdit.visibleOptions.map { it.id })

        // Moving caret to another valid @ token in the same text also reopens candidates.
        val movedCaret = initialEditor.copy(selection = TextRange(initialEditor.text.length))
        val reopenedByCaret = resolveAgentCompletion(movedCaret, roster, dismissedIdentity)
        assertEquals(listOf("beta-ops"), reopenedByCaret.visibleOptions.map { it.id })
    }

    @Test
    fun `ime composition and non-collapsed selection suppress completion and acceptance until resolved`() {
        val roster = listOf(agent("holon-tester", "Holon Tester"))
        val composingEditor = TextFieldValue(
            text = "Check @ho",
            selection = TextRange(9),
            composition = TextRange(6, 9),
        )
        val composingState = resolveAgentCompletion(composingEditor, roster, dismissedIdentity = null)
        assertNull(composingState.match)
        assertTrue(composingState.visibleOptions.isEmpty())
        assertNull(acceptAgentCompletion(composingEditor, AgentCompletion(6, 9, "ho"), "holon-tester"))

        val committedEditor = composingEditor.copy(composition = null)
        val committedState = resolveAgentCompletion(committedEditor, roster, dismissedIdentity = null)
        assertEquals(listOf("holon-tester"), committedState.visibleOptions.map { it.id })

        val rangeSelectedEditor = committedEditor.copy(selection = TextRange(6, 9))
        val rangeSelectedState = resolveAgentCompletion(rangeSelectedEditor, roster, dismissedIdentity = null)
        assertNull(rangeSelectedState.match)
        assertTrue(rangeSelectedState.visibleOptions.isEmpty())
        assertNull(acceptAgentCompletion(rangeSelectedEditor, committedState.match, "holon-tester"))

        val collapsedAgain = rangeSelectedEditor.copy(selection = TextRange(9))
        val reopened = resolveAgentCompletion(collapsedAgain, roster, dismissedIdentity = null)
        assertEquals(listOf("holon-tester"), reopened.visibleOptions.map { it.id })
    }
}
