package run.holon.android.sdk

import java.io.File
import java.io.IOException
import java.net.URI
import java.net.URLDecoder
import java.nio.charset.StandardCharsets
import java.util.concurrent.TimeUnit
import kotlinx.serialization.Serializable
import kotlinx.serialization.KSerializer
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.EventListener
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import run.holon.client.wire.generated.models.AgentListEntry
import run.holon.client.wire.generated.models.SubagentListPage
import run.holon.client.wire.generated.models.CurrentUserResponse
import run.holon.client.wire.generated.models.ErrorResponse
import run.holon.client.wire.generated.models.HandshakeResponse
import run.holon.client.wire.generated.models.NativeSessionResponse
import run.holon.client.wire.generated.models.SessionExchangeRequest

@Serializable
private data class PairingTicketRequest(val ticket: String)

/** Observes SSE reconnect attempts scheduled by the SDK retry loop. */
public fun interface SseRetryObserver {
    public fun onRetryScheduled(path: String, attempt: Int, delayMillis: Long)
}

public fun interface BearerTokenProvider {
    public fun token(): String?
}

public class HolonHttpException @JvmOverloads constructor(
    public val statusCode: Int,
    public val apiError: HolonApiError?,
    public val requestPath: String? = null,
    public val clientInstanceId: String? = null,
    public val retryAfterSeconds: Long? = null,
) : IOException(
    apiError?.let { "${it.code}: ${it.message}" }
        ?: "Holon request failed with HTTP $statusCode",
)

public fun isTransientHttpStatus(statusCode: Int): Boolean =
    statusCode == 408 || statusCode == 425 || statusCode == 429 || statusCode in 500..599

public class HolonProtocolException(
    message: String,
    cause: Throwable? = null,
) : IOException(message, cause)

public data class SessionCredentials(
    public val credential: String,
    public val userId: String,
    public val expiresAt: String?,
)

/**
 * Blocking read-only client for the first Android SDK transport slice.
 *
 * [baseUrl] is the Holon API base URL, including `/api` for a directly connected daemon.
 *
 * Callers must execute these methods away from the Android main thread.
 */
public class HolonHttpClient internal constructor(
    baseUrl: String,
    private val bearerTokenProvider: BearerTokenProvider,
    private val httpClient: OkHttpClient,
    private val sessionCredentialStore: SessionCredentialStore?,
    insecureHttpHosts: Set<String>,
    private val sseRetryObserver: SseRetryObserver? = null,
) {
    /** Identifies the transport generation, never the credential or remote identity. */
    public val instanceId: String = java.util.UUID.randomUUID().toString()
    public constructor(
        baseUrl: String,
        bearerTokenProvider: BearerTokenProvider = BearerTokenProvider { null },
        sessionCredentialStore: SessionCredentialStore? = null,
        insecureHttpHosts: Set<String> = emptySet(),
        eventListenerFactory: EventListener.Factory? = null,
        sseRetryObserver: SseRetryObserver? = null,
    ) : this(
        baseUrl = baseUrl,
        bearerTokenProvider = bearerTokenProvider,
        httpClient =
            defaultHttpClient().let { client ->
                if (eventListenerFactory == null) {
                    client
                } else {
                    client.newBuilder().eventListenerFactory(eventListenerFactory).build()
                }
            },
        sessionCredentialStore = sessionCredentialStore,
        insecureHttpHosts = insecureHttpHosts,
        sseRetryObserver = sseRetryObserver,
    )

    private val baseUrl: HttpUrl = normalizeBaseUrl(baseUrl, insecureHttpHosts)
    private val sseHttpClient: OkHttpClient =
        sseHttpClient(httpClient)

    /** Discovers the server's login method without sending any existing credentials. */
    public fun authenticationMethod(): HolonAuthenticationMethod {
        val response =
            get(
                path = "auth/method",
                serializer = JsonElement.serializer(),
                unauthenticated = true,
            ) as? JsonObject
                ?: throw HolonProtocolException("Holon authentication method response is not an object")
        val mode = (response["mode"] as? JsonPrimitive)?.takeIf { it.isString }?.content
        return when (mode) {
            "local" -> HolonAuthenticationMethod.LocalToken
            "oidc" -> HolonAuthenticationMethod.Oidc
            else -> throw HolonProtocolException("Holon authentication method response has an invalid mode")
        }
    }

    public fun handshake(
        requiredCapabilities: Set<String> = emptySet(),
    ): CompatibilityResult =
        get(
            path = "handshake",
            serializer = HandshakeResponse.serializer(),
        ).checkCompatibility(requiredCapabilities)

    public fun listAgents(): List<AgentSummary> =
        get(
            path = "agents/list",
            serializer = ListSerializer(AgentListEntry.serializer()),
        ).map(AgentListEntry::toAgentSummary)

    public fun foldedSubagents(agentId: String, cursor: String? = null, limit: Int = 5): FoldedSubagentPage {
        require(limit in 1..100)
        val page = get(
            path = "agents/${encodePathSegment(agentId.pathSegment())}/subagents",
            query = buildMap {
                put("filter", "folded")
                put("limit", limit.toString())
                cursor?.let { put("cursor", it) }
            },
            serializer = SubagentListPage.serializer(),
        )
        return FoldedSubagentPage(page.subagents.map { it.toAgentSummary(agentId) }, page.nextCursor)
    }

    /** Reads opaque PNG bytes; capability negotiation belongs to the session owner. */
    public fun readAgentAvatar(
        agentId: String,
        expression: HolonAvatarExpression = HolonAvatarExpression.Neutral,
        size: Int = 128,
    ): ByteArray {
        require(size in setOf(32, 64, 128, 256, 512)) { "Unsupported avatar size: $size" }
        val path = "agents/${encodePathSegment(agentId.pathSegment())}/avatar"
        val maxBytes = 2L * 1024 * 1024
        try {
            val avatarHttpClient =
                httpClient.newBuilder()
                    // Retry belongs to the caller, including recovery of the IOException below.
                    .retryOnConnectionFailure(false)
                    .addNetworkInterceptor { chain ->
                        val response = chain.proceed(chain.request())
                        // Observe 503 before OkHttp can follow up on Retry-After: 0.
                        if (response.code == 503) {
                            response.use {
                                val retryAfterSeconds =
                                    it.header("Retry-After")?.trim()
                                        ?.takeIf { value ->
                                            value.isNotEmpty() && value.all { char -> char in '0'..'9' }
                                        }
                                        ?.toLongOrNull()
                                throw httpException(
                                    it.code,
                                    it.body?.string().orEmpty(),
                                    requestPath = path,
                                    retryAfterSeconds = retryAfterSeconds,
                                )
                            }
                        }
                        response
                    }
                    .build()
            val response =
                avatarHttpClient.newCall(
                    authorizedRequest(
                        path,
                        query = mapOf(
                            "version" to "light-mech-1-vivid-2",
                            "expression" to expression.wireValue,
                            "format" to "png",
                            "size" to size.toString(),
                        ),
                    ).header("Accept", "image/png").get().build(),
                ).execute()
            response.use {
                if (!it.isSuccessful) {
                    throw httpException(
                        it.code,
                        it.body?.string().orEmpty(),
                        requestPath = path,
                    )
                }
                val body = it.body ?: throw HolonProtocolException("Holon returned an empty avatar")
                val contentType = it.header("Content-Type")?.substringBefore(';')?.trim()
                if (!contentType.equals("image/png", ignoreCase = true)) {
                    throw HolonProtocolException("Holon returned a non-PNG avatar")
                }
                if (body.contentLength() > maxBytes) {
                    throw HolonProtocolException("Holon avatar exceeds the 2 MiB limit")
                }
                val source = body.source()
                if (source.request(maxBytes + 1)) {
                    throw HolonProtocolException("Holon avatar exceeds the 2 MiB limit")
                }
                return source.readByteArray().also { bytes ->
                    if (bytes.isEmpty()) throw HolonProtocolException("Holon returned an empty avatar")
                }
            }
        } catch (error: IOException) {
            if (error is HolonHttpException || error is HolonProtocolException) {
                throw error
            }
            throw HolonProtocolException("Holon avatar request failed", error)
        }
    }

    public fun modelCatalog(refresh: Boolean = false): HolonModelCatalog {
        val document = (if (refresh) postJson("models/refresh") else getJson("models")).objectOrNull
            ?: throw HolonProtocolException("Holon model catalog response is not an object")
        val options = linkedMapOf<String, HolonModelOption>()
        (document["available_models"] as? JsonArray).orEmpty().forEach { entry ->
            val option =
                when (entry) {
                    is JsonPrimitive -> {
                        val model = entry.contentOrNull ?: return@forEach
                        HolonModelOption(model, model, model.substringBefore('/'))
                    }
                    is JsonObject -> {
                        val model = entry.string("model_ref") ?: entry.string("model") ?: return@forEach
                        val policy = entry["policy"] as? JsonObject
                        val capabilities = (entry["capabilities"] as? JsonObject)
                            ?: (policy?.get("capabilities") as? JsonObject)
                        HolonModelOption(
                            model = model,
                            displayName = entry.string("display_name") ?: model,
                            provider = entry.string("provider") ?: model.substringBefore('/'),
                            supportsReasoningEffort =
                                policy?.boolean("supports_reasoning") == true ||
                                    capabilities?.boolean("supports_reasoning") == true,
                            reasoningEffortOptions =
                                ((entry["reasoning_effort_options"] as? JsonArray)
                                    ?: (policy?.get("reasoning_effort_options") as? JsonArray))
                                    ?.mapNotNull { it.jsonPrimitive.contentOrNull }
                                    .orEmpty(),
                        )
                    }
                    else -> return@forEach
                }
            options[option.model] = option
        }
        (document["model_availability"] as? JsonArray).orEmpty().forEach { entry ->
            val item = entry as? JsonObject ?: return@forEach
            val model = item.string("model") ?: return@forEach
            val existing = options[model]
            val policy = item["policy"] as? JsonObject
            val capabilities = policy?.get("capabilities") as? JsonObject
            options[model] =
                (existing ?: HolonModelOption(model, item.string("display_name") ?: model, item.string("provider") ?: model.substringBefore('/'))).copy(
                    available = item.boolean("available") ?: existing?.available ?: false,
                    unavailableReason = item.string("unavailable_reason"),
                    supportsReasoningEffort =
                        policy?.boolean("supports_reasoning") == true ||
                            capabilities?.boolean("supports_reasoning") == true ||
                            existing?.supportsReasoningEffort == true,
                    reasoningEffortOptions =
                        (policy?.get("reasoning_effort_options") as? JsonArray)
                            ?.mapNotNull { it.jsonPrimitive.contentOrNull }
                            ?.takeIf { it.isNotEmpty() }
                            ?: existing?.reasoningEffortOptions.orEmpty(),
                )
        }
        return HolonModelCatalog(options.values.sortedBy { it.displayName.lowercase() })
    }

    public fun setAgentModel(agentId: String, model: String, reasoningEffort: String? = null): HolonAgentModelState =
        agentModelState(
            postJson(
                "control/agents/${agentId.pathSegment()}/model",
                buildJsonObject {
                    put("model", model)
                    reasoningEffort?.let { put("reasoning_effort", it) }
                    put("authority_class", "operator_instruction")
                },
            ),
        )

    public fun clearAgentModel(agentId: String): HolonAgentModelState =
        agentModelState(
            postJson(
                "control/agents/${agentId.pathSegment()}/model/clear",
                buildJsonObject { put("authority_class", "operator_instruction") },
            ),
        )

    public fun setAgentAcpModel(agentId: String, modelId: String?) {
        postJson(
            "control/agents/${agentId.pathSegment()}/acp-model",
            buildJsonObject {
                put("action", if (modelId == null) "clear" else "set")
                if (modelId == null) put("target", "model") else put("model_id", modelId)
            },
        )
    }

    public fun setAgentAcpThinkingLevel(agentId: String, thinkingLevel: String?) {
        postJson(
            "control/agents/${agentId.pathSegment()}/acp-model",
            buildJsonObject {
                put("action", if (thinkingLevel == null) "clear" else "set")
                if (thinkingLevel == null) put("target", "thinking_level") else put("thinking_level", thinkingLevel)
            },
        )
    }

    public fun refreshAgentAcpModels(agentId: String) {
        postJson("control/agents/${agentId.pathSegment()}/acp-model/refresh", buildJsonObject {})
    }

    private fun agentModelState(document: HolonJsonDocument): HolonAgentModelState {
        val model = document.objectOrNull?.get("model") as? JsonObject
            ?: document.objectOrNull
            ?: throw HolonProtocolException("Holon agent model response is not an object")
        return HolonAgentModelState(
            runtimeDefaultModel = model.string("runtime_default_model"),
            source = model.string("source") ?: "runtime_default",
            effectiveModel = model.string("effective_model"),
            activeModel = model.string("active_model"),
            overrideReasoningEffort = model.string("override_reasoning_effort"),
        )
    }

    public fun briefReadStates(): List<HolonBriefReadState> {
        val values = getJson("agents/brief-read-states").raw as? JsonArray
            ?: throw HolonProtocolException("Holon brief read states response is not an array")
        return values.map { element ->
            (element as? JsonObject)?.toHolonBriefReadState()
                ?: throw HolonProtocolException("Holon brief read states response contains an invalid state")
        }
    }

    public fun briefReadState(agentId: String): HolonBriefReadState {
        val raw = getJson("agents/${agentId.pathSegment()}/brief-read-state").objectOrNull
            ?: throw HolonProtocolException("Holon brief read state response is not an object")
        return raw.toHolonBriefReadState()
    }

    public fun markBriefRead(agentId: String, readThroughEventSeq: Long): HolonMarkBriefReadResult {
        val raw =
            postJson(
                path = "agents/${agentId.pathSegment()}/brief-read-cursor",
                body = buildJsonObject { put("read_through_event_seq", readThroughEventSeq) },
            ).objectOrNull ?: throw HolonProtocolException("Holon mark brief read response is not an object")
        val state =
            (raw["state"] as? JsonObject)?.toHolonBriefReadState()
                ?: throw HolonProtocolException("Holon mark brief read response is missing state")
        return HolonMarkBriefReadResult(
            appliedReadThroughEventSeq =
                raw.long("applied_read_through_event_seq")
                    ?: throw HolonProtocolException("Holon mark brief read response is missing applied cursor"),
            state = state,
        )
    }

    public fun currentUser(): HolonCurrentUser {
        val response =
            get(
                path = "auth/session/me",
                serializer = CurrentUserResponse.serializer(),
            )
        return HolonCurrentUser(
            userId = response.userId,
            displayName = response.displayName,
            authMethod = response.authMethod,
        )
    }

    public fun rosterSnapshot(): HolonRosterSnapshot {
        val raw = getJson("agents/snapshot").objectOrNull
            ?: throw HolonProtocolException("Holon roster snapshot is not an object")
        val entries = raw["agents"] as? JsonArray
            ?: throw HolonProtocolException("Holon roster snapshot is missing agents")
        val agents =
            entries.mapIndexed { index, element ->
                val entry = element as? JsonObject
                    ?: throw HolonProtocolException("Holon roster entry $index is not an object")
                val agentElement = entry["agent"]
                    ?: throw HolonProtocolException("Holon roster entry $index is missing agent")
                val wire =
                    runCatching {
                        HolonWire.json.decodeFromJsonElement(AgentListEntry.serializer(), agentElement)
                    }.getOrElse { error ->
                        throw HolonProtocolException("Holon roster entry $index is invalid", error)
                    }
                val brief = (entry["latest_brief"] as? JsonObject)?.let { latest ->
                    HolonLatestBrief(
                        briefId = latest.string("brief_id") ?: "unknown-brief",
                        createdAt = latest.string("created_at").orEmpty(),
                        preview = latest.string("preview").orEmpty(),
                        createdEventSeq = latest.long("created_event_seq"),
                    )
                }
                wire.toAgentSummary().copy(latestBrief = brief)
            }
        return HolonRosterSnapshot(
            runtimeId = raw.string("runtime_id")
                ?: throw HolonProtocolException("Holon roster snapshot is missing runtime_id"),
            eventLogEpoch = raw.string("event_log_epoch")
                ?: throw HolonProtocolException("Holon roster snapshot is missing event_log_epoch"),
            visibilityScopeId = raw.string("visibility_scope_id")
                ?: throw HolonProtocolException("Holon roster snapshot is missing visibility_scope_id"),
            agents = agents,
        )
    }

    public fun globalEventStream(): HolonSseConnection =
        openSse(path = "events/stream", deduplicate = false)

    public fun reconnectingRosterHints(
        policy: SseReconnectPolicy = SseReconnectPolicy(),
    ): Sequence<String> =
        reconnectingSse(
            path = "events/stream",
            query = emptyMap(),
            policy = policy,
        ).mapNotNull { event ->
            if (event.event != "agent_roster_hint") {
                null
            } else {
                ((event.json() as? JsonObject)?.string("agent_id"))
                    ?.takeIf(String::isNotBlank)
            }
        }

    public fun agentEventStream(
        agentId: String,
        afterSeq: Long? = null,
        limit: Int? = null,
    ): HolonSseConnection =
        openSse(
            path = "agents/${agentId.pathSegment()}/events/stream",
            query =
                buildMap {
                    afterSeq?.let { put("after_seq", it.toString()) }
                    limit?.let { put("limit", it.toString()) }
                },
            deduplicate = false,
        )

    public fun reconnectingAgentEvents(
        agentId: String,
        afterSeq: Long? = null,
        limit: Int? = null,
        policy: SseReconnectPolicy = SseReconnectPolicy(),
    ): Sequence<HolonAgentEvent> =
        reconnectingSse(
            path = "agents/${agentId.pathSegment()}/events/stream",
            query =
                buildMap {
                    afterSeq?.let { put("after_seq", it.toString()) }
                    limit?.let { put("limit", it.toString()) }
                },
            policy = policy,
        ).map(HolonAgentEvent::from)

    /**
     * Exchanges a bootstrap/control credential for a revocable session credential.
     *
     * When [sessionCredentialStore] was supplied to the client, the returned
     * credential is persisted through that interface only after a valid response.
     */
    public fun exchangeSession(credential: String, nativeVerifier: String? = null): SessionCredentials {
        require(credential.isNotBlank()) { "Session exchange credential must not be blank" }
        val response =
            post(
                path = "auth/session/exchange/native",
                body = SessionExchangeRequest(credential = credential, nativeVerifier = nativeVerifier),
                bodySerializer = SessionExchangeRequest.serializer(),
                responseSerializer = NativeSessionResponse.serializer(),
                unauthenticated = true,
            )
        val session =
            SessionCredentials(
                credential = response.credential,
                userId = response.userId,
                expiresAt = response.expiresAt,
            )
        sessionCredentialStore?.write(session.credential)
        return session
    }

    /** Returns the browser entry point for the server-managed OIDC Authorization Code flow. */
    public fun nativeOidcStartUrl(): String = endpoint("auth/oidc/native/start").toString()

    /** Redeems a short-lived QR ticket without sending any existing session to the pairing endpoint. */
    public fun redeemPairingTicket(ticket: String): SessionCredentials {
        require(ticket.matches(Regex("[0-9a-fA-F]{64}"))) { "Invalid pairing ticket" }
        val response =
            post(
                path = "auth/pairing/redeem/native",
                body = PairingTicketRequest(ticket),
                bodySerializer = PairingTicketRequest.serializer(),
                responseSerializer = NativeSessionResponse.serializer(),
                unauthenticated = true,
            )
        require(response.ok && response.credential.isNotBlank()) { "Invalid pairing session" }
        return SessionCredentials(
            credential = response.credential,
            userId = response.userId,
            expiresAt = response.expiresAt,
        ).also { sessionCredentialStore?.write(it.credential) }
    }

    /**
     * Revokes the current session and clears the platform-provided credential store.
     */
    public fun logout() {
        try {
            postNoContent(
                path = "auth/session/logout",
                preferStoredSession = true,
            )
        } finally {
            sessionCredentialStore?.clear()
        }
    }

    /** Returns a forward-compatible JSON document from a read route. */
    public fun getJson(
        path: String,
        query: Map<String, String> = emptyMap(),
    ): HolonJsonDocument =
        HolonJsonDocument(
            get(
                path = path,
                query = query,
                serializer = JsonElement.serializer(),
            ),
        )

    /** Sends an open JSON request body to a mutation route. */
    public fun postJson(
        path: String,
        body: JsonObject = JsonObject(emptyMap()),
    ): HolonJsonDocument =
        HolonJsonDocument(
            post(
                path = path,
                body = body,
                bodySerializer = JsonElement.serializer(),
                responseSerializer = JsonElement.serializer(),
            ),
        )

    public fun createContentReport(request: HolonContentReportRequest): HolonContentReportReceipt {
        val response = postJson(
            "content-reports",
            buildJsonObject {
                put("agent_id", request.agentId)
                put("turn_id", request.turnId)
                put("message_id", request.messageId)
                put("category", request.category.wireValue)
                request.description?.let { put("description", it) }
                put("client_request_id", request.clientRequestId)
            },
        ).objectOrNull ?: throw HolonProtocolException("Holon content report response is not an object")
        return HolonContentReportReceipt(
            accepted = response["accepted"]?.jsonPrimitive?.contentOrNull?.toBooleanStrictOrNull()
                ?: (response["status"]?.jsonPrimitive?.contentOrNull == "accepted"),
            reportId = response["report_id"]?.jsonPrimitive?.contentOrNull
                ?: throw HolonProtocolException("Holon content report response is missing report_id"),
            createdAt = response["created_at"]?.jsonPrimitive?.contentOrNull
                ?: throw HolonProtocolException("Holon content report response is missing created_at"),
        )
    }

    public fun conversation(
        agentId: String,
        limit: Int? = null,
        before: String? = null,
    ): HolonJsonDocument =
        getJson(
            path = "agents/${agentId.pathSegment()}/conversation",
            query =
                buildMap {
                    limit?.let { put("limit", it.toString()) }
                    before?.let { put("before", it) }
                },
        )

    public fun conversationSnapshot(
        agentId: String,
        limit: Int? = null,
        before: String? = null,
    ): HolonConversationSnapshot =
        HolonConversationSnapshot.from(conversation(agentId, limit, before))

    /** Hydrates canonical messages. Authorization failures remain [HolonHttpException]s. */
    public fun messageBatch(agentId: String, messageIds: List<String>): HolonMessageBatch {
        if (messageIds.isEmpty()) return HolonMessageBatch(emptyList(), emptyList())
        return HolonMessageBatch.from(
            postJson(
                path = "agents/${encodePathSegment(agentId.pathSegment())}/messages:batchGet",
                body = buildJsonObject {
                    put("message_ids", JsonArray(messageIds.map { JsonPrimitive(it) }))
                },
            ),
        )
    }

    public fun conversationActivities(
        agentId: String,
        turnId: String,
        limit: Int? = null,
        before: String? = null,
    ): List<HolonConversationActivity> =
        conversationDetail(agentId, turnId, limit, before).activities

    public fun conversationDetail(
        agentId: String,
        turnId: String,
        limit: Int? = null,
        before: String? = null,
    ): HolonConversationDetail {
        val raw =
            getJson(
                path = "agents/${agentId.pathSegment()}/turns/${turnId.pathSegment()}/activities",
                query = buildMap {
                    limit?.let { put("limit", it.toString()) }
                    before?.let { put("before", it) }
                },
            ).objectOrNull ?: throw HolonProtocolException("Holon activity response is not an object")
        validateConversationVersions(raw)
        val activities = parseConversationActivities(raw)
        val coverage = raw["coverage"] as? JsonObject
        return HolonConversationDetail(
            activities = activities,
            coverageKind = coverage?.string("kind") ?: "unknown",
            coverageReason = coverage?.string("reason"),
            eventLogEpoch = raw.string("event_log_epoch"),
            hasMore = raw["has_more"]?.jsonPrimitive?.contentOrNull?.toBooleanStrictOrNull() ?: false,
            nextBeforeCursor = raw.string("next_before_cursor"),
            raw = raw,
        )
    }

    public fun brief(agentId: String, briefId: String): HolonBrief {
        val raw = getJson("agents/${agentId.pathSegment()}/briefs/${briefId.pathSegment()}").objectOrNull
            ?: throw HolonProtocolException("Holon brief response is not an object")
        val attachments =
            (raw["attachments"] as? JsonArray).orEmpty().mapNotNull { element ->
                val attachment = element as? JsonObject ?: return@mapNotNull null
                HolonBriefAttachment(
                    kind = attachment.string("kind") ?: "unknown",
                    name = attachment.string("name") ?: "Attachment",
                    uri = attachment.string("uri"),
                    value = attachment["value"],
                )
            }
        return HolonBrief(
            id = raw.string("id") ?: briefId,
            agentId = raw.string("agent_id") ?: agentId,
            workItemId = raw.string("work_item_id"),
            kind = raw.string("kind") ?: "turn_result",
            createdAt = raw.string("created_at").orEmpty(),
            text = raw.string("text").orEmpty(),
            attachments = attachments,
            relatedTaskId = raw.string("related_task_id"),
            relatedMessageId = raw.string("related_message_id"),
        )
    }

    public fun agentState(agentId: String): HolonJsonDocument =
        getJson("agents/${agentId.pathSegment()}/state")

    public fun agentWorkspaces(agentId: String): List<HolonWorkspace> {
        val raw = agentState(agentId).objectOrNull
            ?: throw HolonProtocolException("Holon agent state is not an object")
        val workspace = raw["workspace"] as? JsonObject
            ?: throw HolonProtocolException("Holon agent state is missing workspace snapshot")
        return (workspace["workspaces"] as? JsonArray).orEmpty().mapIndexed { index, element ->
            val item = element as? JsonObject
                ?: throw HolonProtocolException("Holon workspace $index is not an object")
            val workspaceId = item.string("workspace_id")
                ?: throw HolonProtocolException("Holon workspace $index is missing workspace_id")
            HolonWorkspace(
                workspaceId = workspaceId,
                alias = item.string("workspace_alias"),
                label = item.string("repo_name") ?: item.string("workspace_alias") ?: workspaceId,
                isActive = item["is_active"]?.jsonPrimitive?.contentOrNull?.toBooleanStrictOrNull() ?: false,
                executionRootId = item.string("execution_root_id"),
                projectionKind = item.string("projection_kind"),
            )
        }
    }

    public fun projectionSnapshot(agentId: String): HolonJsonDocument =
        getJson("agents/${agentId.pathSegment()}/projection-snapshot")

    public fun events(agentId: String): HolonJsonDocument =
        getJson("agents/${agentId.pathSegment()}/events")

    public fun tasks(agentId: String, limit: Int? = null): HolonJsonDocument =
        getJson(
            path = "agents/${agentId.pathSegment()}/tasks",
            query = limit?.let { mapOf("limit" to it.toString()) } ?: emptyMap(),
        )

    public fun taskSnapshots(agentId: String, limit: Int? = null): List<HolonTaskSnapshot> {
        val raw = tasks(agentId, limit).raw
        val values =
            when (raw) {
                is JsonArray -> raw
                is JsonObject -> (raw["tasks"] as? JsonArray).orEmpty()
                else -> throw HolonProtocolException("Holon tasks response is not an array")
            }
        return values.mapIndexed { index, value ->
            (value as? JsonObject)
                ?.let(HolonTaskSnapshot::from)
                ?: throw HolonProtocolException("Holon task $index is not an object")
        }
    }

    public fun taskStatus(agentId: String, taskId: String): HolonJsonDocument =
        getJson("agents/${agentId.pathSegment()}/tasks/${taskId.pathSegment()}")

    public fun taskStatusSnapshot(agentId: String, taskId: String): HolonTaskSnapshot {
        val raw = taskStatus(agentId, taskId).objectOrNull
            ?: throw HolonProtocolException("Holon task status response is not an object")
        return HolonTaskSnapshot.from(raw)
    }

    public fun taskOutput(
        agentId: String,
        taskId: String,
        block: Boolean? = null,
        timeoutMillis: Long? = null,
    ): HolonJsonDocument =
        getJson(
            path = "agents/${agentId.pathSegment()}/tasks/${taskId.pathSegment()}/output",
            query =
                buildMap {
                    block?.let { put("block", it.toString()) }
                    timeoutMillis?.let { put("timeout_ms", it.toString()) }
                },
        )

    public fun taskOutputSnapshot(
        agentId: String,
        taskId: String,
        block: Boolean? = null,
        timeoutMillis: Long? = null,
    ): HolonTaskOutputSnapshot {
        val raw = taskOutput(agentId, taskId, block, timeoutMillis).objectOrNull
            ?: throw HolonProtocolException("Holon task output response is not an object")
        return HolonTaskOutputSnapshot.from((raw["task"] as? JsonObject) ?: raw)
    }

    public fun toolExecution(agentId: String, toolExecutionId: String): HolonJsonDocument =
        getJson(
            "agents/${agentId.pathSegment()}/tool-executions/${toolExecutionId.pathSegment()}",
        )

    public fun toolExecutionSnapshot(
        agentId: String,
        toolExecutionId: String,
    ): HolonToolExecutionSnapshot =
        toolExecution(agentId, toolExecutionId).objectOrNull?.let(HolonToolExecutionSnapshot::from)
            ?: throw HolonProtocolException("Holon tool execution response is not an object")

    public fun artifact(
        agentId: String,
        toolExecutionId: String,
        artifactIndex: Int,
    ): HolonArtifact {
        require(artifactIndex >= 0) { "artifactIndex must be non-negative" }
        val objectValue =
            getJson(
                "agents/${agentId.pathSegment()}/tool-executions/" +
                    "${toolExecutionId.pathSegment()}/artifacts/$artifactIndex",
            ).objectOrNull
                ?: throw HolonProtocolException("Holon returned a non-object artifact response")
        val responseArtifactIndex =
            objectValue.int("artifact_index")
                ?: throw HolonProtocolException("Holon artifact response is missing artifact_index")
        if (responseArtifactIndex != artifactIndex) {
            throw HolonProtocolException(
                "Holon artifact response index $responseArtifactIndex does not match requested index $artifactIndex",
            )
        }
        val responseSize =
            objectValue.long("size")
                ?: throw HolonProtocolException("Holon artifact response is missing size")
        if (responseSize < 0) {
            throw HolonProtocolException("Holon artifact response size must be non-negative")
        }
        val responseContent =
            objectValue.string("content")
                ?: throw HolonProtocolException("Holon artifact response is missing content")
        return HolonArtifact(
            artifactIndex = responseArtifactIndex,
            size = responseSize,
            content = responseContent,
        )
    }

    /**
     * Reads an authorized `workspace://` artifact without exposing or interpreting
     * a host filesystem path. Optional `root` locators are preserved as the
     * workspace API's `execution_root_id` selector.
     */
    public fun downloadWorkspaceArtifact(locator: String): HolonDownloadedArtifact {
        val target = parseWorkspaceLocator(locator)
        return downloadWorkspaceFile(target.workspaceId, target.path, target.rootId)
    }

    public fun downloadWorkspaceArtifactToFile(locator: String, targetFile: File, maxBytes: Long): HolonDownloadedFile {
        val target = parseWorkspaceLocator(locator)
        return downloadWorkspaceFileToFile(target.workspaceId, target.path, targetFile, maxBytes, target.rootId)
    }

    private data class WorkspaceLocatorTarget(val workspaceId: String, val path: String, val rootId: String?)

    private fun parseWorkspaceLocator(locator: String): WorkspaceLocatorTarget {
        val uri = runCatching { URI(locator) }
            .getOrElse { throw HolonProtocolException("Artifact locator is invalid", it) }
        require(uri.scheme == "workspace") { "Only workspace:// artifact locators are supported" }
        val workspaceId = uri.host?.takeIf(String::isNotBlank)
            ?: throw HolonProtocolException("Artifact locator is missing workspace identity")
        val segments = uri.path.orEmpty().trimStart('/').split('/').filter(String::isNotEmpty)
        require(segments.isNotEmpty() && segments.none { it == "." || it == ".." }) {
            "Artifact locator must contain a safe workspace-relative path"
        }
        val rootId = uri.rawQuery
            ?.split('&')
            ?.mapNotNull { field ->
                val parts = field.split('=', limit = 2)
                if (parts.firstOrNull() == "root") {
                    URLDecoder.decode(parts.getOrElse(1) { "" }, StandardCharsets.UTF_8.name())
                } else {
                    null
                }
            }
            ?.firstOrNull()
            ?.takeIf(String::isNotBlank)
        return WorkspaceLocatorTarget(workspaceId, segments.joinToString("/"), rootId)
    }

    public fun browseWorkspaceDirectory(
        workspaceId: String,
        path: String = "",
        executionRootId: String? = null,
    ): HolonWorkspaceDirectory {
        val safePath = safeWorkspacePath(path)
        val endpoint = workspaceFilePath(workspaceId, safePath)
        val raw = getJson(
            endpoint,
            executionRootId?.let { mapOf("execution_root_id" to it) } ?: emptyMap(),
        ).objectOrNull ?: throw HolonProtocolException("Holon workspace listing is not an object")
        if (raw.string("type") != "directory") {
            throw HolonProtocolException("Holon workspace path is not a directory")
        }
        val entries = (raw["entries"] as? JsonArray).orEmpty().mapIndexed { index, element ->
            val entry = element as? JsonObject
                ?: throw HolonProtocolException("Holon workspace entry $index is not an object")
            HolonWorkspaceEntry(
                name = entry.string("name")
                    ?: throw HolonProtocolException("Holon workspace entry $index is missing name"),
                type = entry.string("type") ?: "unknown",
                size = entry.long("size") ?: 0,
                modified = entry.long("modified"),
                mediaType = entry.string("mime_type"),
            )
        }
        return HolonWorkspaceDirectory(
            workspaceId = raw.string("workspace_id") ?: workspaceId,
            executionRootId = raw.string("execution_root_id") ?: executionRootId,
            path = raw.string("path") ?: safePath,
            rootKind = raw.string("root_kind"),
            entries = entries,
        )
    }

    public fun resolveFileReference(reference: HolonFileReference): HolonFileReferenceResult {
        val input = buildJsonObject {
            when (reference) {
                is HolonFileReference.AbsolutePath -> {
                    put("type", "absolute_path")
                    put("absolute_path", reference.path)
                }
                is HolonFileReference.WorkspaceUri -> {
                    put("type", "workspace_uri")
                    put("workspace_uri", reference.uri)
                }
            }
        }
        val response = postJson(
            "file-references/resolve",
            buildJsonObject { put("references", JsonArray(listOf(input))) },
        ).objectOrNull ?: throw HolonProtocolException("Holon file reference response is not an object")
        val result = (response["results"] as? JsonArray)?.singleOrNull() as? JsonObject
            ?: throw HolonProtocolException("Holon file reference response has no result")
        return when (result.string("status")) {
            "resolved" -> {
                val location = result["location"] as? JsonObject
                    ?: throw HolonProtocolException("Holon resolved file has no location")
                HolonFileReferenceResult.Resolved(
                    HolonResolvedFileLocation(
                        workspaceId = location.string("workspace_id")?.takeIf(String::isNotBlank)
                            ?: throw HolonProtocolException("Holon resolved file has no workspace identity"),
                        executionRootId = location.string("execution_root_id")?.takeIf(String::isNotBlank)
                            ?: throw HolonProtocolException("Holon resolved file has no execution root identity"),
                        path = location.string("path") ?: throw HolonProtocolException("Holon resolved file has no path"),
                        absolutePath = location.string("absolute_path")
                            ?: throw HolonProtocolException("Holon resolved file has no absolute path"),
                        kind = location.string("kind") ?: throw HolonProtocolException("Holon resolved file has no kind"),
                        rootKind = location.string("root_kind")
                            ?: throw HolonProtocolException("Holon resolved file has no root kind"),
                    ),
                )
            }
            "unresolved" -> HolonFileReferenceResult.Unresolved(
                reason = result.string("reason") ?: "unknown",
                message = result.string("message") ?: "文件位置无法解析",
            )
            else -> throw HolonProtocolException("Holon returned an unknown file reference status")
        }
    }

    public fun downloadWorkspaceFile(
        workspaceId: String,
        path: String,
        executionRootId: String? = null,
    ): HolonDownloadedArtifact {
        val safePath = safeWorkspacePath(path)
        require(safePath.isNotEmpty()) { "Workspace file path must not be empty" }
        val response =
            try {
                httpClient.newCall(
                    authorizedRequest(
                        path = workspaceFilePath(workspaceId, safePath),
                        query = buildMap {
                            put("download", "true")
                            executionRootId?.let { put("execution_root_id", it) }
                        },
                    ).header("Accept", "application/octet-stream").get().build(),
                ).execute()
            } catch (error: IOException) {
                throw HolonProtocolException("Holon workspace file request failed", error)
            }
        response.use {
            val body = it.body
            if (!it.isSuccessful) {
                throw httpException(
                    it.code,
                    body?.string().orEmpty(),
                    requestPath = workspaceFilePath(workspaceId, safePath),
                )
            }
            val bytes = body?.bytes() ?: throw HolonProtocolException("Holon returned an empty artifact")
            return HolonDownloadedArtifact(
                bytes = bytes,
                mediaType = it.header("Content-Type")?.substringBefore(';') ?: "application/octet-stream",
                fileName = safePath.substringAfterLast('/'),
            )
        }
    }

    public fun downloadWorkspaceFileToFile(
        workspaceId: String,
        path: String,
        targetFile: File,
        maxBytes: Long,
        executionRootId: String? = null,
    ): HolonDownloadedFile {
        require(maxBytes > 0) { "文件大小上限必须大于零" }
        val safePath = safeWorkspacePath(path)
        require(safePath.isNotEmpty()) { "Workspace file path must not be empty" }
        val response = try {
            httpClient.newCall(
                authorizedRequest(
                    path = workspaceFilePath(workspaceId, safePath),
                    query = buildMap {
                        put("download", "true")
                        executionRootId?.let { put("execution_root_id", it) }
                    },
                ).header("Accept", "application/octet-stream").get().build(),
            ).execute()
        } catch (error: IOException) {
            throw HolonProtocolException("Holon workspace file request failed", error)
        }
        response.use {
            val body = it.body
            if (!it.isSuccessful) {
                throw httpException(
                    it.code,
                    body?.string().orEmpty(),
                    requestPath = workspaceFilePath(workspaceId, safePath),
                )
            }
            body ?: throw HolonProtocolException("Holon returned an empty artifact")
            if (body.contentLength() > maxBytes) throw HolonProtocolException("文件超过本机读取上限（$maxBytes 字节）")
            var copied = 0L
            targetFile.outputStream().use { output ->
                body.byteStream().use { input ->
                    val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
                    while (true) {
                        val read = input.read(buffer)
                        if (read < 0) break
                        copied += read
                        if (copied > maxBytes) throw HolonProtocolException("文件超过本机读取上限（$maxBytes 字节）")
                        output.write(buffer, 0, read)
                    }
                }
            }
            return HolonDownloadedFile(
                mediaType = it.header("Content-Type")?.substringBefore(';') ?: "application/octet-stream",
                fileName = safePath.substringAfterLast('/'),
                size = copied,
            )
        }
    }

    public fun enqueue(agentId: String, body: JsonObject): HolonEnqueueResult {
        val objectValue =
            postJson("agents/${agentId.pathSegment()}/enqueue", body).objectOrNull
                ?: throw HolonProtocolException("Holon returned a non-object enqueue response")
        return HolonEnqueueResult(
            ok = objectValue["ok"]?.toString()?.toBoolean() ?: false,
            agentId = objectValue.string("agent_id") ?: agentId,
            messageId = objectValue.string("message_id"),
            raw = objectValue,
        )
    }

    public fun enqueueText(agentId: String, text: String): HolonEnqueueResult =
        enqueue(
            agentId,
            buildJsonObject {
                put("text", text)
            },
        )

    public fun sendOperatorPrompt(
        agentId: String,
        text: String,
        clientRequestId: String,
        attachments: List<HolonPromptAttachment> = emptyList(),
        workItemId: String? = null,
    ): HolonPromptReceipt {
        require(text.isNotBlank() || attachments.isNotEmpty()) {
            "Operator prompt must contain text or an attachment"
        }
        require(clientRequestId.isNotBlank()) { "clientRequestId must not be blank" }
        val body =
            buildJsonObject {
                put("text", text)
                put("client_request_id", clientRequestId)
                workItemId?.takeIf(String::isNotBlank)?.let { put("work_item_id", it) }
                put(
                    "attachments",
                    JsonArray(
                        attachments.map { attachment ->
                            buildJsonObject {
                                put("kind", attachment.kind)
                                attachment.name?.let { put("name", it) }
                                put("media_type", attachment.mediaType)
                                put("data_base64", attachment.dataBase64)
                            }
                        },
                    ),
                )
            }
        val response = postJson("control/agents/${agentId.pathSegment()}/prompt", body).objectOrNull
            ?: throw HolonProtocolException("Holon prompt response is not an object")
        return HolonPromptReceipt(
            agentId = response.string("agent_id") ?: agentId,
            messageId = response.string("message_id")
                ?: throw HolonProtocolException("Holon prompt response is missing message_id"),
            disposition = response.string("disposition") ?: "accepted",
        )
    }

    public fun workItemSnapshots(agentId: String, limit: Int? = null): List<HolonWorkItemSnapshot> {
        val raw =
            getJson(
                path = "agents/${agentId.pathSegment()}/work-items",
                query = limit?.let { mapOf("limit" to it.toString()) } ?: emptyMap(),
            ).raw
        val values =
            when (raw) {
                is JsonArray -> raw
                is JsonObject -> (raw["items"] as? JsonArray).orEmpty()
                else -> throw HolonProtocolException("Holon work-items response is not an array")
            }
        return values.mapIndexed { index, value ->
            (value as? JsonObject)
                ?.let(HolonWorkItemSnapshot::from)
                ?: throw HolonProtocolException("Holon work item $index is not an object")
        }
    }

    public fun workItemSnapshot(agentId: String, workItemId: String): HolonWorkItemSnapshot {
        val raw = getJson(
            "agents/${agentId.pathSegment()}/work-items/${workItemId.pathSegment()}",
        ).objectOrNull ?: throw HolonProtocolException("Holon work item response is not an object")
        return HolonWorkItemSnapshot.from(raw)
    }

    public fun createCommandTask(agentId: String, body: JsonObject): HolonJsonDocument =
        postJson("control/agents/${agentId.pathSegment()}/tasks", body)

    public fun taskInput(
        agentId: String,
        taskId: String,
        body: JsonObject,
    ): HolonJsonDocument =
        postJson(
            "control/agents/${agentId.pathSegment()}/tasks/${taskId.pathSegment()}/input",
            body,
        )

    public fun stopTask(
        agentId: String,
        taskId: String,
        body: JsonObject = JsonObject(emptyMap()),
    ): HolonJsonDocument =
        postJson(
            "control/agents/${agentId.pathSegment()}/tasks/${taskId.pathSegment()}/stop",
            body,
        )

    public fun abortCurrentRun(
        agentId: String,
        runId: String,
    ): HolonJsonDocument =
        postJson(
            "control/agents/${agentId.pathSegment()}/current-run/abort",
            buildJsonObject {
                put("run_id", runId)
                put("mode", "idle_after_abort")
                put("authority_class", "operator_instruction")
            },
        )

    public fun openSse(
        path: String,
        query: Map<String, String> = emptyMap(),
        lastEventId: String? = null,
        deduplicate: Boolean = true,
    ): HolonSseConnection {
        val request =
            authorizedRequest(path, query = query)
                .header("Accept", "text/event-stream")
                .apply {
                    lastEventId?.takeIf(String::isNotBlank)?.let {
                        header("Last-Event-ID", it)
                    }
                }
                .get()
                .build()
        val call = sseHttpClient.newCall(request)
        val response = call.execute()
        if (!response.isSuccessful) {
            val body = response.body?.string().orEmpty()
            val statusCode = response.code
            response.close()
            throw httpException(statusCode, body, requestPath = path)
        }
        val body =
            response.body
                ?: run {
                    response.close()
                    throw HolonProtocolException("Holon returned an empty SSE response")
                }
        return HolonSseConnection(
            body = body,
            deduplicator = if (deduplicate) HolonSseDeduplicator() else null,
            cancelCall = call::cancel,
        )
    }

    public fun conversationStream(
        agentId: String,
        after: String? = null,
        limit: Int? = null,
        activityLimit: Int? = null,
        lastEventId: String? = null,
        deduplicate: Boolean = true,
    ): HolonSseConnection =
        openSse(
            path = "agents/${agentId.pathSegment()}/conversation/stream",
            query =
                buildMap {
                    after?.let { put("after", it) }
                    limit?.let { put("limit", it.toString()) }
                    activityLimit?.let { put("activity_limit", it.toString()) }
                },
            lastEventId = lastEventId,
            deduplicate = deduplicate,
        )

    /**
     * Reconnects after clean disconnects, carrying the last SSE cursor and
     * dropping duplicate frames. The sequence ends after [policy.maxAttempts]
     * consecutive reconnects without a newly emitted event.
     */
    public fun reconnectingConversationStream(
        agentId: String,
        after: String? = null,
        limit: Int? = null,
        activityLimit: Int? = null,
        policy: SseReconnectPolicy = SseReconnectPolicy(),
    ): Sequence<HolonSseEvent> =
        reconnectingSse(
            path = "agents/${agentId.pathSegment()}/conversation/stream",
            query =
                buildMap {
                    after?.let { put("after", it) }
                    limit?.let { put("limit", it.toString()) }
                    activityLimit?.let { put("activity_limit", it.toString()) }
                },
            policy = policy,
        )

    public fun conversationChanges(
        agentId: String,
        after: String? = null,
        limit: Int? = null,
        activityLimit: Int? = null,
        lastEventId: String? = null,
    ): Sequence<HolonConversationStreamEvent> =
        sequence {
            val connection =
                conversationStream(
                    agentId = agentId,
                    after = after,
                    limit = limit,
                    activityLimit = activityLimit,
                    lastEventId = lastEventId,
                )
            try {
                for (event in connection.events()) {
                    yield(event.toConversationEvent())
                }
            } finally {
                connection.close()
            }
        }

    public fun reconnectingConversationChanges(
        agentId: String,
        after: String? = null,
        limit: Int? = null,
        activityLimit: Int? = null,
        policy: SseReconnectPolicy = SseReconnectPolicy(),
    ): Sequence<HolonConversationStreamEvent> =
        reconnectingConversationStream(
            agentId = agentId,
            after = after,
            limit = limit,
            activityLimit = activityLimit,
            policy = policy,
        ).map(HolonSseEvent::toConversationEvent)

    private fun reconnectingSse(
        path: String,
        query: Map<String, String>,
        policy: SseReconnectPolicy,
    ): Sequence<HolonSseEvent> =
        sequence {
            val deduplicator = HolonSseDeduplicator()
            var attempts = 0
            var lastEventId: String? = null
            var lastRetryableError: IOException? = null
            while (true) {
                var emitted = false
                try {
                    val connection =
                        openSse(
                            path = path,
                            query = query,
                            lastEventId = lastEventId,
                            deduplicate = false,
                        )
                    try {
                        for (event in connection.events()) {
                            lastEventId = event.id ?: lastEventId
                            if (deduplicator.accept(event)) {
                                emitted = true
                                yield(event)
                            }
                        }
                    } finally {
                        connection.close()
                    }
                } catch (error: IOException) {
                    if (!error.isRetryableSseFailure()) {
                        throw error
                    }
                    lastRetryableError = error
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                    return@sequence
                }
                if (attempts >= policy.maxAttempts) {
                    if (!emitted) {
                        lastRetryableError?.let { throw it }
                    }
                    return@sequence
                }
                if (emitted) {
                    attempts = 0
                    lastRetryableError = null
                }
                val delayMillis =
                    (policy.initialDelayMillis shl attempts.coerceAtMost(20))
                        .coerceAtMost(policy.maxDelayMillis)
                sseRetryObserver?.onRetryScheduled(
                    path = path,
                    attempt = attempts + 1,
                    delayMillis = delayMillis,
                )
                if (delayMillis > 0) {
                    try {
                        Thread.sleep(delayMillis)
                    } catch (_: InterruptedException) {
                        Thread.currentThread().interrupt()
                        return@sequence
                    }
                }
                attempts++
            }
        }

    private fun <T> get(
        path: String,
        query: Map<String, String> = emptyMap(),
        serializer: KSerializer<T>,
        unauthenticated: Boolean = false,
    ): T {
        try {
            val response =
                httpClient
                    .newCall(
                        (if (unauthenticated) {
                            Request.Builder().url(endpoint(path, query))
                        } else {
                            authorizedRequest(path, query = query)
                        }).get().build(),
                    )
                    .execute()
            response.use {
                val body = it.body?.string().orEmpty()
                if (!it.isSuccessful) {
                    throw httpException(it.code, body, requestPath = path)
                }

                return try {
                    HolonWire.json.decodeFromString(serializer, body)
                } catch (error: Exception) {
                    throw HolonProtocolException(
                        "Holon returned an invalid response for /$path",
                        error,
                    )
                }
            }
        } catch (error: IOException) {
            if (error is HolonHttpException || error is HolonProtocolException) {
                throw error
            }
            throw HolonProtocolException("Holon request failed", error)
        }
    }

    private fun <Request, Response> post(
        path: String,
        body: Request,
        bodySerializer: KSerializer<Request>,
        responseSerializer: KSerializer<Response>,
        unauthenticated: Boolean = false,
    ): Response {
        val requestBody =
            HolonWire.json
                .encodeToString(bodySerializer, body)
                .toRequestBody("application/json".toMediaType())
        try {
            val response =
                httpClient
                    .newCall(
                        (if (unauthenticated) Request.Builder().url(endpoint(path)) else authorizedRequest(path))
                            .post(requestBody).build(),
                    )
                    .execute()
            response.use {
                val responseText = it.body?.string().orEmpty()
                if (!it.isSuccessful) {
                    throw httpException(it.code, responseText, requestPath = path)
                }
                return try {
                    HolonWire.json.decodeFromString(responseSerializer, responseText)
                } catch (error: Exception) {
                    throw HolonProtocolException(
                        "Holon returned an invalid response for /$path",
                        error,
                    )
                }
            }
        } catch (error: IOException) {
            if (error is HolonHttpException || error is HolonProtocolException) {
                throw error
            }
            throw HolonProtocolException("Holon request failed", error)
        }
    }

    private fun postNoContent(
        path: String,
        preferStoredSession: Boolean = false,
    ) {
        try {
            val response =
                httpClient
                    .newCall(
                        authorizedRequest(path, preferStoredSession = preferStoredSession)
                            .post(ByteArray(0).toRequestBody(null))
                            .build(),
                    )
                    .execute()
            response.use {
                val body = it.body?.string().orEmpty()
                if (!it.isSuccessful) {
                    throw httpException(it.code, body, requestPath = path)
                }
            }
        } catch (error: IOException) {
            if (error is HolonHttpException || error is HolonProtocolException) {
                throw error
            }
            throw HolonProtocolException("Holon request failed", error)
        }
    }

    private fun authorizedRequest(
        path: String,
        preferStoredSession: Boolean = false,
        query: Map<String, String> = emptyMap(),
    ): Request.Builder {
        val requestBuilder = Request.Builder().url(endpoint(path, query))
        val storedSessionCredential = sessionCredentialStore?.read()?.takeIf(String::isNotBlank)
        val providerCredential = bearerTokenProvider.token()?.takeIf(String::isNotBlank)
        (if (preferStoredSession) {
            storedSessionCredential ?: providerCredential
        } else {
            providerCredential ?: storedSessionCredential
        })
            ?.let { token ->
                requestBuilder.header("Authorization", "Bearer $token")
            }
        return requestBuilder
    }

    private fun httpException(
        statusCode: Int,
        body: String,
        requestPath: String? = null,
        retryAfterSeconds: Long? = null,
    ): HolonHttpException {
        val apiError =
            runCatching {
                HolonWire.json.decodeFromString(ErrorResponse.serializer(), body)
            }.getOrNull()?.toHolonApiError()
        // Transport reports facts. The session owner decides whether this response
        // still belongs to the active login before invalidating any credentials.
        return HolonHttpException(statusCode, apiError, requestPath, instanceId, retryAfterSeconds)
    }

    private fun endpoint(
        path: String,
        query: Map<String, String> = emptyMap(),
    ): HttpUrl {
        val resolved =
            checkNotNull(baseUrl.resolve(path)) {
                "Failed to resolve Holon endpoint: $path"
            }
        require(resolved.host == baseUrl.host && resolved.port == baseUrl.port) {
            "Holon endpoint must remain on the configured origin"
        }
        return resolved
            .newBuilder()
            .apply {
                query.forEach { (name, value) ->
                    addQueryParameter(name, value)
                }
            }
            .build()
    }

    private fun workspaceFilePath(workspaceId: String, path: String): String =
        buildString {
            append("workspaces/")
            append(workspaceId.pathSegment())
            append("/files")
            if (path.isNotEmpty()) {
                append('/')
                append(path.split('/').joinToString("/") { encodePathSegment(it) })
            }
        }

    private fun safeWorkspacePath(path: String): String {
        val segments = path.trim('/').split('/').filter(String::isNotEmpty)
        require(segments.none { it == "." || it == ".." }) {
            "Workspace path must not contain dot segments"
        }
        return segments.joinToString("/")
    }

    private fun String.pathSegment(): String {
        require(isNotBlank() && !contains('/')) {
            "Holon path identifiers must be non-blank and must not contain '/'"
        }
        return this
    }

    private fun encodePathSegment(value: String): String =
        HttpUrl.Builder()
            .scheme("https")
            .host("placeholder.invalid")
            .addPathSegment(value)
            .build()
            .encodedPathSegments
            .last()

    public companion object {
        // Connect fails fast so a dead network is recognized quickly; the whole-call bound stays
        // generous because a slow server is not an offline client.
        internal fun defaultHttpClient(): OkHttpClient =
            OkHttpClient.Builder()
                .connectTimeout(10, TimeUnit.SECONDS)
                .callTimeout(90, TimeUnit.SECONDS)
                .followRedirects(false)
                .followSslRedirects(false)
                .build()

        internal fun defaultSseHttpClient(): OkHttpClient =
            sseHttpClient(defaultHttpClient())

        private fun sseHttpClient(httpClient: OkHttpClient): OkHttpClient =
            httpClient
                .newBuilder()
                .callTimeout(0, TimeUnit.MILLISECONDS)
                .readTimeout(45, TimeUnit.SECONDS)
                .build()

        internal fun normalizeBaseUrl(
            value: String,
            insecureHttpHosts: Set<String> = emptySet(),
        ): HttpUrl {
            val parsed =
                requireNotNull(value.toHttpUrlOrNull()) {
                    "Holon base URL must be an absolute HTTP(S) URL"
                }
            require(parsed.username.isEmpty() && parsed.password.isEmpty()) {
                "Holon base URL must not contain user information"
            }
            require(parsed.query == null && parsed.fragment == null) {
                "Holon base URL must not contain a query or fragment"
            }
            require(
                parsed.scheme == "https" ||
                    isLoopbackHttp(parsed) ||
                    (parsed.scheme == "http" && parsed.host in insecureHttpHosts),
            ) {
                "Holon base URL must use HTTPS except for loopback development"
            }

            val normalizedPath = parsed.encodedPath.trimEnd('/') + "/"
            return parsed.newBuilder().encodedPath(normalizedPath).build()
        }

        private fun isLoopbackHttp(url: HttpUrl): Boolean =
            url.scheme == "http" &&
                (
                    url.host == "localhost" ||
                        url.host == "::1" ||
                        isIpv4Loopback(url.host)
                )

        private fun isIpv4Loopback(host: String): Boolean {
            val octets = host.split('.')
            return octets.size == 4 &&
                octets.first() == "127" &&
                octets.all { octet ->
                    octet.isNotEmpty() &&
                        octet.all(Char::isDigit) &&
                        (octet.length == 1 || octet.first() != '0') &&
                        octet.toIntOrNull() in 0..255
                }
        }
    }
}

internal fun parseConversationActivities(raw: JsonObject): List<HolonConversationActivity> =
    (raw["activities"] as? JsonArray).orEmpty().mapIndexedNotNull { index, element ->
        val activity = element as? JsonObject
            ?: throw HolonProtocolException("Holon activity $index is not an object")
        HolonConversationActivity(
            id = activity.string("id") ?: return@mapIndexedNotNull null,
            kind = activity.string("kind") ?: "unknown",
            summary = activity.string("summary").orEmpty().displayTextPreview(),
            eventSeq = (activity["key"] as? JsonObject)?.long("event_seq"),
            revision = activity.long("revision"),
            raw = activity,
        )
    }
