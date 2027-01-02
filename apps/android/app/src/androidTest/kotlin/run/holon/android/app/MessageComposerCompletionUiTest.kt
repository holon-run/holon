package run.holon.android.app

import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.unit.dp
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import run.holon.android.sdk.AgentSummary

@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class MessageComposerCompletionUiTest {
    @get:Rule val compose = createEmptyComposeRule()

    private val fakeAgents = listOf(
        agent("holon-tester", "Holon Tester"),
        agent("release-notes", "Release Notes"),
        agent("research", "Research"),
    )

    @Test
    fun clickingCandidateRewritesTokenWithAgentIdWithoutSending() {
        withComposer { harness ->
            compose.onNode(hasSetTextAction()).performClick()
            compose.onNode(hasSetTextAction()).performTextInput("Check @re")
            compose.waitForIdle()

            compose.onNodeWithContentDescription("release-notes Release Notes").assertIsDisplayed()
            compose.onNodeWithContentDescription("research Research").assertIsDisplayed()
            compose.onNodeWithContentDescription("holon-tester Holon Tester").assertDoesNotExist()

            compose.onNodeWithContentDescription("research Research").performClick()
            compose.waitForIdle()

            assertEquals("Check @agent:research", harness.draft.value)
            compose.onNodeWithContentDescription("release-notes Release Notes").assertDoesNotExist()
            compose.onNodeWithContentDescription("research Research").assertDoesNotExist()
            assertEquals(0, harness.sendCount.get())
        }
    }

    @Test
    fun arrowSelectionAndEnterAcceptsHighlightedCandidateWithoutSending() {
        withComposer { harness ->
            compose.onNode(hasSetTextAction()).performClick()
            compose.onNode(hasSetTextAction()).performTextInput("Ask @re")
            compose.waitForIdle()

            compose.onNodeWithContentDescription("release-notes Release Notes").assertIsDisplayed()
            compose.onNodeWithContentDescription("research Research").assertIsDisplayed()

            compose.onNode(hasSetTextAction()).performKeyInput {
                pressKey(Key.DirectionDown)
            }
            compose.waitForIdle()
            compose.onNode(hasSetTextAction()).performKeyInput {
                pressKey(Key.Enter)
            }
            compose.waitForIdle()

            assertEquals("Ask @agent:research", harness.draft.value)
            compose.onNodeWithContentDescription("release-notes Release Notes").assertDoesNotExist()
            compose.onNodeWithContentDescription("research Research").assertDoesNotExist()
            assertEquals(0, harness.sendCount.get())
        }
    }

    @Test
    fun arrowWrapAndTabAcceptsHighlightedCandidateWithoutSending() {
        withComposer { harness ->
            compose.onNode(hasSetTextAction()).performClick()
            compose.onNode(hasSetTextAction()).performTextInput("Ask @re")
            compose.waitForIdle()

            compose.onNode(hasSetTextAction()).performKeyInput {
                pressKey(Key.DirectionUp)
            }
            compose.waitForIdle()
            compose.onNode(hasSetTextAction()).performKeyInput {
                pressKey(Key.Tab)
            }
            compose.waitForIdle()

            assertEquals("Ask @agent:research", harness.draft.value)
            compose.onNodeWithContentDescription("research Research").assertDoesNotExist()
            assertEquals(0, harness.sendCount.get())
        }
    }

    @Test
    fun escapeDismissesCandidatesAcrossRecompositionAndReopensOnEditWithoutSending() {
        withComposer { harness ->
            compose.onNode(hasSetTextAction()).performClick()
            compose.onNode(hasSetTextAction()).performTextInput("Ping @r")
            compose.waitForIdle()

            compose.onNodeWithContentDescription("holon-tester Holon Tester").assertIsDisplayed()
            compose.onNodeWithContentDescription("release-notes Release Notes").assertIsDisplayed()
            compose.onNodeWithContentDescription("research Research").assertIsDisplayed()

            compose.onNode(hasSetTextAction()).performKeyInput {
                pressKey(Key.Escape)
            }
            compose.waitForIdle()

            compose.onNodeWithContentDescription("holon-tester Holon Tester").assertDoesNotExist()
            compose.onNodeWithContentDescription("release-notes Release Notes").assertDoesNotExist()
            compose.onNodeWithContentDescription("research Research").assertDoesNotExist()

            // Recompose with the exact same draft and caret; panel must remain dismissed.
            compose.runOnUiThread { harness.recomposeTick.value += 1 }
            compose.waitForIdle()

            compose.onNodeWithContentDescription("holon-tester Holon Tester").assertDoesNotExist()
            compose.onNodeWithContentDescription("release-notes Release Notes").assertDoesNotExist()
            compose.onNodeWithContentDescription("research Research").assertDoesNotExist()

            // Editing the query produces a new completion identity and reopens the panel.
            compose.onNode(hasSetTextAction()).performTextInput("e")
            compose.waitForIdle()

            assertEquals("Ping @re", harness.draft.value)
            compose.onNodeWithContentDescription("release-notes Release Notes").assertIsDisplayed()
            compose.onNodeWithContentDescription("research Research").assertIsDisplayed()
            compose.onNodeWithContentDescription("holon-tester Holon Tester").assertDoesNotExist()
            assertEquals(0, harness.sendCount.get())
        }
    }

    private fun withComposer(
        initialDraft: String = "",
        agents: List<AgentSummary> = fakeAgents,
        test: (ComposerHarness) -> Unit,
    ) {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val language = UiCopy.preference()
        UiCopy.select(context, "en")
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                val harness = ComposerHarness(
                    draft = mutableStateOf(initialDraft),
                    recomposeTick = mutableIntStateOf(0),
                )
                scenario.onActivity { activity ->
                    activity.setContent {
                        HolonTheme {
                            Box(Modifier.width(360.dp)) {
                                MessageComposer(
                                    draft = harness.draft.value,
                                    agents = agents,
                                    attachments = emptyList(),
                                    sending = false,
                                    staging = false,
                                    canStop = false,
                                    stopping = false,
                                    onDraft = { harness.draft.value = it },
                                    onSend = { harness.sendCount.incrementAndGet() },
                                    onStop = {},
                                    onRemove = {},
                                    onImage = {},
                                    onFile = {},
                                    onCamera = {},
                                    modelLabel = "model-${harness.recomposeTick.value}",
                                    onModel = {},
                                )
                            }
                        }
                    }
                }
                compose.waitForIdle()
                test(harness)
            }
        } finally {
            UiCopy.select(context, language)
        }
    }

    private class ComposerHarness(
        val draft: MutableState<String>,
        val recomposeTick: MutableState<Int>,
        val sendCount: AtomicInteger = AtomicInteger(0),
    )

    private fun agent(id: String, displayName: String) =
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
}
