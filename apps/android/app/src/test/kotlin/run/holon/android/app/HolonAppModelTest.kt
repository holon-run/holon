package run.holon.android.app

import java.net.URI
import java.net.URLDecoder
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlinx.serialization.json.buildJsonObject
import run.holon.android.sdk.AgentSummary
import run.holon.android.sdk.HolonBriefReadState
import run.holon.android.sdk.HolonConversationTurn
import run.holon.android.sdk.HolonLatestBrief

class HolonAppModelTest {
    @Test
    fun `one saved network stays available on the sign in screen`() {
        val profile = NetworkProfile("network-b", "Lab", "https://lab.example/api/", false)

        assertEquals(true, shouldShowSavedNetworks(false, listOf(profile)))
        assertEquals(false, shouldShowSavedNetworks(false, emptyList()))
        assertEquals(false, shouldShowSavedNetworks(true, listOf(profile)))
    }

    @Test
    fun `address is normalized to API root`() {
        assertEquals("https://holon.example/api/", normalizeAddress("https://holon.example"))
        assertEquals("https://holon.example/api/", normalizeAddress("https://holon.example/api/"))
        assertFailsWith<IllegalArgumentException> {
            normalizeAddress("https://holon.example/other")
        }
        assertEquals(
            "http://10.0.2.2:7878/api/",
            normalizeAddress("http://10.0.2.2:7878", allowInsecureHttp = true),
        )
        assertFailsWith<IllegalArgumentException> {
            normalizeAddress("http://192.168.1.10:7878")
        }
        assertEquals(
            "http://192.168.1.10:7878/api/",
            normalizeAddress("http://192.168.1.10:7878", allowInsecureHttp = true),
        )
        assertEquals(
            "http://100.92.113.47:7878/api/",
            normalizeAddress("http://100.92.113.47:7878", allowInsecureHttp = true),
        )
    }

    @Test
    fun `native OIDC URL does not duplicate the API slash`() {
        val baseUrl = normalizeAddress("http://10.0.2.2:7878", allowInsecureHttp = true)
        val proof = run.holon.android.sdk.NativeLoginProof.create()
        val state = "login-state & encoded"
        val url = URI(nativeOidcLoginUrl(baseUrl, state, proof))
        val parameters =
            url.rawQuery.split("&").associate {
                val (key, value) = it.split("=", limit = 2)
                key to URLDecoder.decode(value, "UTF-8")
            }

        assertEquals(
            "http://10.0.2.2:7878/api/auth/oidc/native/start",
            url.toString().substringBefore("?"),
        )
        assertEquals(state, parameters["state"])
        assertEquals(proof.challenge, parameters["code_challenge"])
        assertEquals(false, parameters["state"].isNullOrBlank())
        assertEquals(false, parameters["code_challenge"].isNullOrBlank())
        assertEquals("S256", parameters["code_challenge_method"])
        assertEquals(false, parameters.containsKey("native_verifier"))
    }

    @Test
    fun `all profiles isolate host identity and credential migration is profile specific`() {
        val baseUrl = "https://holon.example/api/"
        val legacyId = legacyNetworkId(baseUrl)
        val legacyScope = cacheScopeKey("runtime", "user", "visibility")

        assertEquals("$legacyId:${baseUrl.length}:$baseUrl:$legacyScope", scopeKeyForNetwork(legacyId, baseUrl, "runtime", "user", "visibility"))
        assertEquals(
            "new-network:${baseUrl.length}:$baseUrl:$legacyScope",
            scopeKeyForNetwork("new-network", baseUrl, "runtime", "user", "visibility"),
        )
        assertEquals(
            true,
            shouldMigrateLegacyCredential(
                NetworkProfile(
                    networkId = legacyId,
                    displayName = "holon",
                    baseUrl = baseUrl,
                    allowInsecureHttp = false,
                ),
            ),
        )
        assertEquals(
            false,
            shouldMigrateLegacyCredential(
                NetworkProfile(
                    networkId = "new-network",
                    displayName = "other",
                    baseUrl = "https://other.example/api/",
                    allowInsecureHttp = false,
                ),
            ),
        )
    }

    @Test
    fun `reply alone does not outrank a newer brief`() {
        val ready = agent("ready", "2026-09-24T11:00:00Z")
        val olderAttention =
            agent("attention", "2026-09-23T11:00:00Z").copy(
                schedulingPosture = "waiting_for_operator",
                waitingReason = "awaiting_operator_input",
            )

        assertEquals(
            listOf("ready", "attention"),
            HolonUiState(agents = listOf(ready, olderAttention)).recentAgents.map { it.id },
        )
    }

    @Test
    fun `read state and reply badges do not override activity order`() {
        val read = agent("read", "2026-09-25T10:00:00Z")
        val unread = agent("unread", "2026-09-24T10:00:00Z")
        val attention = agent("attention", "2026-09-23T10:00:00Z").copy(schedulingPosture = "waiting_for_operator")
        val state = HolonUiState(
            agents = listOf(read, unread, attention),
            briefReadStates = mapOf(
                read.id to readState(read.id, unreadCount = 0),
                unread.id to readState(unread.id, unreadCount = 2),
                attention.id to readState(attention.id, unreadCount = 0),
            ),
            briefReadStatesLoaded = true,
            readBriefIds = mapOf(read.id to read.latestBrief!!.briefId),
            readBriefsLoaded = true,
        )

        assertEquals(listOf("read", "unread", "attention"), state.recentAgents.map { it.id })
        assertEquals(false, read.hasUnreadBrief(state.readBriefIds))
        assertEquals(true, unread.hasUnreadBrief(state.readBriefIds))
    }

    @Test
    fun `legacy unread indicators do not override activity order`() {
        val read = agent("read", "2026-09-25T10:00:00Z")
        val unread = agent("unread", "2026-09-24T10:00:00Z")
        val state =
            HolonUiState(
                agents = listOf(read, unread),
                readBriefIds = mapOf(read.id to read.latestBrief!!.briefId),
                readBriefsLoaded = true,
            )

        assertEquals(listOf("read", "unread"), state.recentAgents.map { it.id })
    }

    @Test
    fun `roster ranks by activity then name and id with only unattended stopped agents last`() {
        val old = "2026-09-20T10:00:00Z"
        val stopped = agent("stopped", "2026-09-28T10:00:00Z").copy(runtimeStatus = "stopped")
        val blocked = agent("blocked", old).copy(
            runtimeStatus = "stopped",
            operatorAttentionKind = "blocked",
            operatorAttentionSince = "2026-09-26T10:00:00Z",
        )
        val agents = listOf(
            stopped, blocked, agent("boot", old).copy(runtimeStatus = "booting"),
            agent("worker", "2026-09-21T10:00:00Z").copy(schedulingPosture = "active_turn"),
            agent("a", old).copy(displayName = "Zulu"),
            agent("c", old).copy(displayName = " alpha "),
            agent("b", old).copy(displayName = "ALPHA"),
            agent("input", "invalid"), agent("brief", "2026-09-27T10:00:00Z"),
        )
        val state = HolonUiState(
            agents = agents,
            operatorPreviews = mapOf(
                "input" to OperatorPreview("hello", "2026-09-25T10:00:00Z"),
                "brief" to OperatorPreview("earlier", old),
            ),
        )
        val expected = listOf("brief", "blocked", "input", "worker", "b", "c", "boot", "a", "stopped")
        assertEquals(expected, state.recentAgents.map { it.id })
        assertEquals(expected, state.agentGroups().map { it.root.id })
    }

    @Test
    fun `cache scope includes visibility boundary without separator collisions`() {
        assertEquals("1:a|2:bc|1:d", cacheScopeKey("a", "bc", "d"))
        assertEquals("2:ab|1:c|1:d", cacheScopeKey("ab", "c", "d"))
    }

    @Test
    fun `prompt body sizing includes base64 and json escaping`() {
        val attachment =
            StagedAttachment(
                kind = "file",
                name = "a\"b.txt",
                mediaType = "text/plain",
                localPath = "/unused",
                size = 3,
            )
        val expected =
            """{"text":"hi","client_request_id":"request-1","attachments":[{"kind":"file","name":"a\"b.txt","media_type":"text/plain","data_base64":"AQID"}]}"""

        assertEquals(
            expected.toByteArray(Charsets.UTF_8).size.toLong(),
            encodedPromptBodySize("hi", listOf(attachment), "request-1"),
        )
    }

    @Test
    fun `only an unfinished active turn is shown as executing`() {
        val active = turn(executionKind = "active")
        val staleActive = turn(executionKind = "active", completedAt = "2026-09-25T08:00:00Z")
        val terminal = turn(executionKind = "terminal", resultKind = "none", completedAt = "2026-09-25T08:00:00Z")

        assertEquals(true, active.isRunning())
        assertEquals(ui("执行中"), active.compactStatusText())
        assertEquals(false, staleActive.isRunning())
        assertEquals(null, staleActive.compactStatusText())
        assertEquals(false, terminal.isRunning())
        assertEquals(ui("等待中"), terminal.compactStatusText())
    }

    private fun agent(id: String, createdAt: String) =
        AgentSummary(
            id = id,
            displayName = id,
            isDefault = false,
            registryStatus = "active",
            runtimeStatus = "awake_idle",
            effectiveModel = "test",
            pending = 0,
            currentRunId = null,
            schedulingPosture = "idle",
            latestBrief = HolonLatestBrief("brief-$id", createdAt, "done", 1),
        )

    private fun readState(agentId: String, unreadCount: Int) =
        HolonBriefReadState(
            agentId = agentId,
            eventHeadSeq = 10,
            eventLogEpoch = "epoch",
            oldestRetainedSeq = 1,
            readThroughEventSeq = 8,
            resetRequired = false,
            retentionGap = false,
            revision = 1,
            unreadCount = unreadCount,
            visibilityScopeId = "scope",
        )

    private fun turn(
        executionKind: String,
        resultKind: String = "pending",
        completedAt: String? = null,
    ) =
        HolonConversationTurn(
            id = "turn-1",
            summary = "",
            presentationClass = "operator",
            inputs = emptyList(),
            executionKind = executionKind,
            terminalOutcome = if (executionKind == "terminal") "completed" else null,
            resultKind = resultKind,
            attentionKind = null,
            briefIds = emptyList(),
            startedAt = "2026-09-25T07:59:00Z",
            completedAt = completedAt,
            settled = false,
            raw = buildJsonObject {},
        )
}
