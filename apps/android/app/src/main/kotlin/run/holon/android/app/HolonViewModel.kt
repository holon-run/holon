package run.holon.android.app

import android.app.Application
import android.content.Context
import android.net.Uri
import android.os.Looper
import androidx.core.content.FileProvider
import androidx.core.content.edit
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.createSavedStateHandle
import androidx.lifecycle.viewmodel.CreationExtras
import androidx.lifecycle.viewModelScope
import java.net.URLEncoder
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import run.holon.android.sdk.AgentSummary
import run.holon.android.sdk.HolonModelCatalog
import run.holon.android.sdk.HolonBrief
import run.holon.android.sdk.HolonBriefReadState
import run.holon.android.sdk.HolonConversationActivity
import run.holon.android.sdk.HolonConversationSnapshot
import run.holon.android.sdk.HolonConversationTurn
import run.holon.android.sdk.HolonContentReportCategory
import run.holon.android.sdk.HolonHttpException
import run.holon.android.sdk.HolonFileReferenceResult
import run.holon.android.sdk.HolonRosterSnapshot
import run.holon.android.sdk.HolonSseConnection
import run.holon.android.sdk.HolonToolExecutionSnapshot
import run.holon.android.sdk.HolonWorkItemSnapshot
import run.holon.android.sdk.HolonTaskSnapshot
import run.holon.android.sdk.HolonTaskOutputSnapshot
import run.holon.android.sdk.HolonWorkspace
import run.holon.android.sdk.HolonWorkspaceDirectory

internal fun nativeOidcLoginUrl(
    baseUrl: String,
    loginState: String,
    proof: run.holon.android.sdk.NativeLoginProof,
): String {
    val query =
        listOf(
            "state" to loginState,
            "code_challenge" to proof.challenge,
            "code_challenge_method" to "S256",
        ).joinToString("&") { (key, value) -> "$key=${URLEncoder.encode(value, "UTF-8")}" }
    return "${baseUrl.trimEnd('/')}/auth/oidc/native/start?$query"
}

internal fun HolonHttpException.isStaleAgentEventCursor(): Boolean =
    statusCode == 404 && apiError?.code == "cursor_not_found"


private const val SESSION_KEEPALIVE_INTERVAL_MILLIS = 15 * 60 * 1000L
private const val RELEASE_UPDATE_CHECK_INTERVAL_MILLIS = 24 * 60 * 60 * 1000L


internal class HolonViewModel(
    application: Application,
    private val repository: HolonRepository,
    internal val traceRecorder: TraceRecorder,
    private val savedState: SavedStateHandle = SavedStateHandle(),
) : AndroidViewModel(application) {
    internal val screenActions = AndroidScreenActions(this)
    private val mutableState = MutableStateFlow(HolonUiState(baseUrl = defaultBaseUrl()))
    val state: StateFlow<HolonUiState> = mutableState.asStateFlow()
    internal val runtimeBrowserSession = repository.sessions.state
    internal val avatarSession = repository.sessions.state

    internal fun createAvatarRepository(lease: SessionLease): AgentAvatarRepository =
        AgentAvatarRepository(
            read = { key -> lease.client.readAgentAvatar(key.agentId, key.expression, key.pixels) },
            isCurrent = { activeAvatarLease(state.value, repository.sessions.current) === lease },
            isNetworkAllowed = { state.value.online && state.value.rosterState == AgentRosterState.Synced },
            onAuthenticationFailure = { error -> handleRuntimeFailure(error, lease) },
            diskCache = repository.avatarCache.scope(lease.session.scopeKey) {
                activeAvatarLease(state.value, repository.sessions.current) === lease
            },
        )

    internal fun isRuntimeBrowserLeaseCurrent(lease: SessionLease): Boolean =
        repository.sessions.current === lease && state.value.phase == AppPhase.Ready &&
            state.value.switchingNetworkId == null && state.value.session?.scopeKey == lease.session.scopeKey

    internal fun bindRuntimeBrowserCookie(lease: SessionLease, url: String, writeCookie: (String) -> Unit) {
        check(isRuntimeBrowserLeaseCurrent(lease))
        repository.bindRuntimeBrowserCookie(lease, url, state.value.allowInsecureHttp, writeCookie)
    }

    internal fun runtimeBrowserAuthenticationFailed(lease: SessionLease) {
        if (repository.sessions.current === lease) handleRuntimeFailure(SessionScopeChangedException(lease.client.instanceId))
    }

    internal fun revalidateRuntimeBrowserSession(lease: SessionLease, result: (Boolean) -> Unit) {
        viewModelScope.launch {
            runCatching { withContext(Dispatchers.IO) { repository.validateRuntimeBrowserSession(lease) } }
                .onSuccess { result(repository.sessions.current === lease) }
                .onFailure { handleRuntimeFailure(it); result(false) }
        }
    }
    private val restoredNavigation = NavigationBookmark.read(savedState)
    private val oidcPreferences =
        application.getSharedPreferences("holon_oidc_login", Context.MODE_PRIVATE)
    private val releaseUpdatePreferences =
        application.getSharedPreferences("holon_release_updates", Context.MODE_PRIVATE)
    private val releaseUpdateChecker = ChannelUpdateChecker(application)
    private val releaseUpdatePreferenceKey = "last_successful_check_${BuildConfig.UPDATE_CHANNEL}"
    private var releaseUpdateJob: Job? = null
    private val nativeProofStore = createSessionStore(application)
    private var authenticationProbeJob: Job? = null
    private var authenticationProbeGeneration = 0L
    private var conversationJob: Job? = null
    private var conversationSync: ConversationSyncCoordinator<ConversationBundle>? = null
    private var conversationSyncGeneration = 0L
    @Volatile private var conversationStream: HolonSseConnection? = null
    // SSE readers block threads; keep them off the pool used by foreground sends and file staging.
    private val eventStreamIo = Dispatchers.IO.limitedParallelism(2)
    @Volatile private var liveEventLogEpoch: String? = null
    private var activityOpenGeneration = 0L
    private var olderActivitiesJob: Job? = null
    private var activityRepairJob: Job? = null
    // A new tail must not invalidate a manual page in flight. Background repair does not hold this lock.
    private val activityPageMutex = Mutex()
    private val detailRefresh = TurnDetailRefresh(viewModelScope)

    /** Supersedes paged windows and in-flight page reads whenever the open turn changes. */
    private fun resetActivityDetail() {
        activityOpenGeneration++
        olderActivitiesJob?.cancel()
        olderActivitiesJob = null
        activityRepairJob?.cancel()
        activityRepairJob = null
        detailRefresh.cancel()
    }
    private var sourceInspectionJob: Job? = null
    private var sourceRequestId = 0L
    private var workspaceBrowseJob: Job? = null
    private var artifactJob: Job? = null
    private var workspaceBrowseGeneration = 0L
    private var workspaceBrowseRequest: WorkspaceBrowseRequest? = null
    private var refreshConversationOnRoster = false
    private val transientFailures = TransientNetworkFailureTracker()
    private val sessionResetBarrier = SessionResetBarrier(viewModelScope)
    private var sessionTransitionGeneration = 0L
    private var briefReadStateScope: String? = null
    private var taskRefreshJob: Job? = null
    private var taskRefreshPending = false
    private val operatorPreviewLoader = AgentPreviewLoader(
        scope = viewModelScope,
        read = { id: String -> withContext(Dispatchers.IO) { repository.operatorPreview(id) } },
        onLoaded = { id, preview -> mutableState.update { it.copy(operatorPreviews = it.operatorPreviews + (id to preview)) } },
        onFailure = { error ->
            if (error.isAuthenticationFailure() || error is SessionScopeChangedException) handleRuntimeFailure(error)
        },
    )
    private val liveRosterRefresh = RosterHintThrottle(
        scope = viewModelScope,
        windowMillis = LIVE_ROSTER_REFRESH_WINDOW_MILLIS,
        isCurrent = { foreground && state.value.phase == AppPhase.Ready },
        refresh = { rosterRefresh.request() },
    )
    private val foregroundSync = ForegroundSyncCoordinator(
        scope = viewModelScope,
        open = repository::openRosterHints,
        onConnected = {
            liveRosterRefresh.onConnected()
            state.value.agents.forEach { operatorPreviewLoader.request(it.id) }
        },
        onHint = { id ->
            liveRosterRefresh.onHint()
            if (state.value.agents.any { it.id == id }) operatorPreviewLoader.request(id)
            if (state.value.selectedAgent?.id == id && state.value.agentSection == AgentSection.Work) refreshTasks()
        },
        onFailure = ::handleRuntimeFailure,
        reader = eventStreamIo,
    )
    private val briefReadStateWriter = BriefReadStateWriter(
        scope = viewModelScope,
        write = { id, through -> saveBriefRead(id, through) },
        onFailure = { error ->
            traceRecorder.record(TraceScope.Global, TraceLevel.WARN, "read-state", "read-state.save.failed",
                statusCode = (error as? HolonHttpException)?.statusCode,
                attributes = mapOf("error" to error::class.simpleName.orEmpty(), "code" to (error as? HolonHttpException)?.apiError?.code.orEmpty()))
            if (error.isAuthenticationFailure() || error is SessionScopeChangedException) handleRuntimeFailure(error)
        },
    )
    private val rosterRefresh = RosterRefreshCoordinator(
        scope = viewModelScope,
        read = { withContext(Dispatchers.IO) { repository.refreshSessionAndRoster() } },
        onLoaded = { (session, roster) -> acceptRoster(session, roster) },
        onFailure = ::handleRuntimeFailure,
        onRefreshing = { refreshing -> mutableState.update { it.copy(rosterRefreshing = refreshing) } },
    )
    private val briefReadStateLoader = BriefReadStateLoader(
        scope = viewModelScope,
        read = {
            val scopeKey = state.value.session?.scopeKey
            val agents = state.value.agents
            val snapshot = withContext(Dispatchers.IO) {
                try {
                    BriefReadSnapshot.Server(repository.briefReadStates())
                } catch (error: Throwable) {
                    if (!isBriefReadStateUnsupported(error)) throw error
                    BriefReadSnapshot.Legacy(repository.readBriefIds(agents))
                }
            }
            if (scopeKey != state.value.session?.scopeKey) throw CancellationException("Session changed")
            snapshot
        },
        onLoaded = { snapshot -> mutableState.update { it.withBriefReadSnapshot(snapshot) } },
        onFailure = { error ->
            if (error.isAuthenticationFailure() || error is SessionScopeChangedException) {
                handleRuntimeFailure(error)
            } else {
                mutableState.update { it.withBriefReadFailure(error) }
            }
        },
    )
    private var sessionKeepAliveJob: Job? = null
    @Volatile private var foreground = true
    private val draftSaveJobs = mutableMapOf<String, Job>()
    private val composerSaveJobs = mutableMapOf<String, Job>()
    private var draftRevision = 0L
    private var attachmentRevision = 0L
    @Volatile private var liveSyncGeneration = 0L
    private var briefScope: String? = null
    private val readingCache = linkedMapOf<String, ConversationReadingState>()
    private fun rememberConversation() {
        val current = state.value
        val agent = current.selectedAgent ?: return
        val key = "${current.session?.scopeKey}:${agent.id}"
        readingCache.remove(key)
        readingCache[key] = ConversationReadingState.from(current)
        while (readingCache.size > 4) readingCache.remove(readingCache.keys.first())
    }
    private val briefLoader = BriefLoader(
        scope = viewModelScope,
        read = { id: String ->
            val agent = state.value.selectedAgent ?: error("No conversation")
            withContext(Dispatchers.IO) { repository.brief(agent.id, id) }
        },
        onLoading = { id -> mutableState.update { it.copy(briefLoads = it.briefLoads + (id to BriefLoadState.Loading)) } },
        onLoaded = { id, brief -> mutableState.update { it.copy(briefs = it.briefs + (id to brief), briefLoads = it.briefLoads - id) } },
        onFailure = { id, error ->
            if (error.isAuthenticationFailure() || error is SessionScopeChangedException) {
                handleRuntimeFailure(error)
            } else {
                mutableState.update { it.copy(briefLoads = it.briefLoads + (id to BriefLoadState.Failed(humanError(error)))) }
            }
        },
    )

    init {
        observeNavigationBookmarks(viewModelScope, state, savedState)
        viewModelScope.launch {
            val (profiles, result) =
                runCatching { withContext(Dispatchers.IO) {
                    repository.networkProfiles() to repository.resume()
                } }.getOrElse { error ->
                    if (error is CancellationException) throw error
                    // A temporarily unavailable credential store must not destroy its contents.
                    mutableState.update { it.copy(phase = AppPhase.SignedOut, error = humanError(error)) }
                    return@launch
                }
            when (result) {
                ResumeResult.NoSession ->
                    mutableState.update { it.copy(phase = AppPhase.SignedOut, networkProfiles = profiles) }
                is ResumeResult.Ready -> {
                    transientFailures.reset()
                    mutableState.update {
                        it.copy(
                            phase = AppPhase.Ready,
                            online = true,
                            lastSyncedAt = System.currentTimeMillis(),
                            session = result.session,
                            baseUrl = result.session.baseUrl,
                            networkProfiles = profiles,
                            agents = result.roster.agents,
                            rosterState = AgentRosterState.Synced,
                        )
                    }
                    loadBriefReadStates()
                    startLiveSync(result.roster.agents, result.roster.eventLogEpoch)
                    viewModelScope.launch(Dispatchers.IO) { runCatching { repository.retryOutbox() } }
                }
                is ResumeResult.Offline -> {
                    mutableState.update {
                        it.copy(
                            phase = AppPhase.Ready,
                            online = false,
                            session = result.session,
                            baseUrl = result.session.baseUrl,
                            networkProfiles = profiles,
                            agents = result.cached.map(AgentProjectionEntity::toAgentSummary),
                            rosterState = if (result.cached.isEmpty()) AgentRosterState.NotLoaded else AgentRosterState.Cached,
                            statusMessage = if (result.cached.isEmpty()) "当前离线，暂无本地缓存" else "当前离线，显示上次同步内容",
                        )
                    }
                    transientFailures.markResumedOffline()
                    loadBriefReadStates()
                    refresh(showProgress = false)
                }
                is ResumeResult.Incompatible ->
                    mutableState.update {
                        it.copy(
                            phase = AppPhase.SignedOut,
                            networkProfiles = profiles,
                            baseUrl = result.baseUrl,
                            error = result.message,
                        )
                    }
            }
            restoredNavigation?.takeIf { it.scopeKey == state.value.session?.scopeKey }?.let { bookmark ->
                selectMainDestination(bookmark.destination)
                bookmark.agentFor(state.value)?.let { agent ->
                    openAgent(agent)
                    selectAgentSection(bookmark.section)
                }
            }
        }
    }

    fun setBaseUrl(value: String) = resetConnectionAddress(value, allowHttp = false)

    private fun resetConnectionAddress(address: String, allowHttp: Boolean) {
        if (state.value.busy && authenticationProbeJob?.isActive != true) return
        authenticationProbeGeneration += 1
        authenticationProbeJob?.cancel()
        authenticationProbeJob = null
        if (oidcPreferences.contains("state")) {
            oidcPreferences.edit { clear() }
            runCatching { nativeProofStore.clear("oidc-login-proof") }
        }
        mutableState.update {
            it.forConnectionAddress(address = address, allowHttp = allowHttp).copy(busy = false)
        }
    }

    fun applyScannedAddress(value: String) {
        if (state.value.busy) return
        runCatching {
            val uri = java.net.URI(value.trim())
            if (uri.path == "/login" || uri.rawFragment != null) {
                parseScannedPairing(value)
            } else {
                normalizeScannedAddress(value)
            }
        }
            .onSuccess { scanned ->
                when (scanned) {
                    is ScannedPairing -> mutableState.update { it.copy(pendingPairing = scanned, error = null) }
                    is String -> setBaseUrl(scanned)
                }
            }
            .onFailure { error ->
                mutableState.update {
                    it.copy(pendingPairing = null, error = error.message ?: "二维码地址无效")
                }
            }
    }

    fun cancelPairing() = mutableState.update { it.copy(pendingPairing = null) }

    fun confirmPairing() {
        val pairing = state.value.pendingPairing ?: return
        mutableState.update { it.copy(pendingPairing = null) }
        login(pairing)
    }

    fun reportScanFailure() {
        mutableState.update { it.copy(error = "二维码读取失败，请重试或手动输入地址") }
    }
    fun setToken(value: String) = mutableState.update { it.copy(token = value, error = null) }
    fun toggleToken() = mutableState.update { it.copy(showToken = !it.showToken) }
    fun setAllowInsecureHttp(value: Boolean) =
        resetConnectionAddress(state.value.baseUrl, allowHttp = value)
    fun setSearch(value: String) = mutableState.update { it.copy(search = value) }

    fun subagentAction(rootId: String, action: SubagentAction) {
        val current = state.value
        val window = current.agentsState.subagents[rootId] ?: SubagentWindow()
        val next = when (action) {
            SubagentAction.Toggle -> window.copy(expanded = !window.expanded)
            SubagentAction.More -> window.copy(limit = window.limit + SubagentPageSize)
            SubagentAction.Load -> {
                if (window.request != null || !current.online || current.session == null) return
                window.copy(request = Any(), failed = false)
            }
        }
        mutableState.update { it.copy(subagents = it.agentsState.subagents + (rootId to next)) }
        if (action != SubagentAction.Load) return
        viewModelScope.launch {
            val page = try {
                val lease = repository.sessions.capture()
                check(lease.session.scopeKey == current.session?.scopeKey)
                withContext(Dispatchers.IO) {
                    repository.sessions.read(lease) { it.foldedSubagents(rootId, window.page?.nextCursor, SubagentPageSize) }
                }
            } catch (error: CancellationException) {
                throw error
            } catch (_: Exception) {
                null
            }
            mutableState.update { state ->
                val latest = state.agentsState.subagents[rootId]
                if (latest == null || latest.request !== next.request) return@update state
                val result = if (page == null) latest.copy(request = null, failed = true) else latest.append(page)
                state.copy(subagents = state.agentsState.subagents + (rootId to result))
            }
        }
    }

    fun beginAddNetwork() {
        val current = state.value
        if (current.phase != AppPhase.Ready || current.busy || current.session == null) return
        invalidateLiveSync()
        mutableState.update(HolonUiState::forAddingNetwork)
    }

    fun cancelAddNetwork() {
        val current = state.value
        if (current.phase != AppPhase.AddingNetwork || current.busy) return
        mutableState.update(HolonUiState::afterCancelAddingNetwork)
        if (foreground) {
            startLiveSync(state.value.agents)
            refresh(showProgress = false)
        }
    }

    fun switchNetwork(networkId: String) {
        val before = state.value
        val profile = before.networkProfiles.firstOrNull { it.networkId == networkId } ?: return
        if (before.busy || before.session?.networkId == networkId) return
        val generation = invalidateLiveSync()
        sessionTransitionGeneration += 1
        mutableState.update { it.forSwitchingNetwork(profile) }
        sessionResetBarrier.beginTransition()
        viewModelScope.launch {
            try {
                sessionResetBarrier.await()
            runCatching {
                withContext(Dispatchers.IO) {
                    repository.switchNetwork(networkId) { cached ->
                        withContext(Dispatchers.Main.immediate) {
                            if (generation != liveSyncGeneration) throw CancellationException("Network switch superseded")
                            mutableState.update {
                                it.copy(
                                    session = cached.session,
                                    agents = cached.cached.map(AgentProjectionEntity::toAgentSummary),
                                    rosterState = if (cached.cached.isEmpty()) AgentRosterState.NotLoaded else AgentRosterState.Cached,
                                    statusMessage = if (cached.cached.isEmpty()) "正在加载 Agent…" else "上次同步内容 · 更新中",
                                )
                            }
                        }
                    } to repository.networkProfiles()
                }
            }.onSuccess { (result, profiles) ->
                if (generation != liveSyncGeneration) {
                    return@onSuccess
                }
                when (result) {
                    ResumeResult.NoSession ->
                        mutableState.update {
                            it.copy(
                                phase = AppPhase.SignedOut,
                                busy = false,
                                switchingNetworkId = null,
                                networkProfiles = profiles,
                                baseUrl = profile.baseUrl,
                                token = "",
                                allowInsecureHttp = false,
                                session = null,
                                agents = emptyList(),
                                rosterState = AgentRosterState.NotLoaded,
                                statusMessage = null,
                            )
                        }
                    is ResumeResult.Ready -> {
                        transientFailures.reset()
                        mutableState.update {
                            it.copy(
                                phase = AppPhase.Ready,
                                busy = false,
                                switchingNetworkId = null,
                                online = true,
                                lastSyncedAt = System.currentTimeMillis(),
                                networkProfiles = profiles,
                                session = result.session,
                                baseUrl = result.session.baseUrl,
                                agents = result.roster.agents,
                                rosterState = AgentRosterState.Synced,
                                statusMessage = null,
                                briefReadStates = emptyMap(),
                                briefReadStatesLoaded = false,
                                readBriefIds = emptyMap(),
                                readBriefsLoaded = false,
                            )
                        }
                        loadBriefReadStates()
                        if (foreground) {
                            startLiveSync(result.roster.agents, result.roster.eventLogEpoch, generation)
                        }
                    }
                    is ResumeResult.Offline ->
                        mutableState.update {
                            it.copy(
                                phase = AppPhase.Ready,
                                busy = false,
                                switchingNetworkId = null,
                                online = false,
                                networkProfiles = profiles,
                                session = result.session,
                                baseUrl = result.session.baseUrl,
                                agents = result.cached.map(AgentProjectionEntity::toAgentSummary),
                                rosterState = if (result.cached.isEmpty()) AgentRosterState.NotLoaded else AgentRosterState.Cached,
                                statusMessage = if (result.cached.isEmpty()) "当前离线，暂无本地缓存" else "当前离线，显示上次同步内容",
                                briefReadStates = emptyMap(),
                                briefReadStatesLoaded = false,
                                readBriefIds = emptyMap(),
                                readBriefsLoaded = false,
                            )
                        }
                    is ResumeResult.Incompatible ->
                        mutableState.update {
                            it.copy(
                                phase = AppPhase.SignedOut,
                                busy = false,
                                switchingNetworkId = null,
                                networkProfiles = profiles,
                                baseUrl = result.baseUrl,
                                allowInsecureHttp = false,
                                session = null,
                                agents = emptyList(),
                                rosterState = AgentRosterState.NotLoaded,
                                error = result.message,
                                statusMessage = null,
                            )
                        }
                }
            }.onFailure { error ->
                if (error is CancellationException) throw error
                if (generation == liveSyncGeneration) {
                    mutableState.update {
                        it.copy(busy = false, switchingNetworkId = null, error = humanError(error), statusMessage = null)
                    }
                }
            }
            } finally {
                sessionResetBarrier.endTransition()
            }
        }
    }

    fun deleteNetwork(networkId: String) {
        val before = state.value
        if (!before.canDeleteNetwork(networkId)) return
        val deletingCurrent = before.session?.networkId == networkId
        val transitioningSession = deletingCurrent || before.session == null
        val pendingWrites = if (deletingCurrent) (draftSaveJobs.values + composerSaveJobs.values).toList() else emptyList()
        val generation = if (deletingCurrent) {
            sessionTransitionGeneration += 1
            workspaceBrowseGeneration += 1
            workspaceBrowseJob?.cancel()
            pendingWrites.forEach { it.cancel() }
            draftSaveJobs.clear()
            composerSaveJobs.clear()
            invalidateLiveSync()
        } else liveSyncGeneration
        if (transitioningSession) sessionResetBarrier.beginTransition()
        mutableState.update { it.copy(busy = true, error = null, statusMessage = "正在删除网络…") }
        viewModelScope.launch {
            try {
                if (transitioningSession) sessionResetBarrier.await()
                pendingWrites.forEach { it.join() }
                val profiles = withContext(Dispatchers.IO) {
                    repository.deleteNetwork(networkId)
                    repository.networkProfiles()
                }
                mutableState.update {
                    it.afterDeletingNetwork(networkId, profiles, sessionIsCurrent = generation == liveSyncGeneration)
                }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Throwable) {
                val profiles = withContext(Dispatchers.IO) {
                    runCatching { repository.networkProfiles() }.getOrDefault(before.networkProfiles)
                }
                mutableState.update {
                    if (generation != liveSyncGeneration) return@update it.copy(networkProfiles = profiles)
                    // Deleting the current network invalidates its lease before local cleanup.
                    val next = if (deletingCurrent) before.afterDeletingNetwork(networkId, profiles)
                    else it.copy(busy = false, networkProfiles = profiles)
                    next.copy(error = humanError(error), statusMessage = null)
                }
            } finally {
                if (transitioningSession) sessionResetBarrier.endTransition()
                if (!deletingCurrent && generation == liveSyncGeneration &&
                    state.value.session?.scopeKey == before.session?.scopeKey &&
                    isCurrentLiveSync(foreground, state.value.phase, generation, liveSyncGeneration)
                ) {
                    startLiveSync(state.value.agents)
                    state.value.selectedAgent?.let { agent ->
                        if (conversationSync?.isActive != true) {
                            startConversationStream(agent, state.value.conversation?.snapshotCursor)
                        }
                    }
                }
            }
        }
    }

    private fun loadBriefReadStates() {
        val scopeKey = state.value.session?.scopeKey ?: return
        if (scopeKey != briefReadStateScope) {
            briefReadStateLoader.reset()
            briefReadStateScope = scopeKey
        }
        if (foreground) briefReadStateLoader.request()
    }

    fun markBriefRead(agentId: String, readThroughEventSeq: Long) {
        val current = state.value
        if (current.selectedAgent?.id != agentId) return
        val latestBriefId = current.selectedAgent?.latestBrief?.briefId ?: return
        val existing = current.briefReadStates[agentId]
        if (
            (current.briefReadStatesLoaded && existing != null && existing.readThroughEventSeq >= readThroughEventSeq) ||
            (!current.briefReadStatesLoaded && current.readBriefsLoaded && current.readBriefIds[agentId] == latestBriefId)
        ) {
            return
        }
        if (foreground && current.session != null) briefReadStateWriter.request(agentId, readThroughEventSeq)
    }

    private suspend fun saveBriefRead(agentId: String, through: Long) {
        val scopeKey = state.value.session?.scopeKey ?: throw CancellationException("No session")
        val briefId = state.value.agents.firstOrNull { it.id == agentId }?.latestBrief?.briefId ?: return
        try {
            val result = withContext(Dispatchers.IO) { repository.markBriefRead(agentId, through) }
            if (state.value.session?.scopeKey == scopeKey) mutableState.update { current ->
                val previous = current.briefReadStates[agentId]
                current.copy(briefReadStates = current.briefReadStates +
                    (agentId to if (previous != null && previous.eventLogEpoch == result.state.eventLogEpoch &&
                        previous.visibilityScopeId == result.state.visibilityScopeId && previous.revision > result.state.revision) previous else result.state),
                    briefReadStatesLoaded = true)
            }
        } catch (error: Throwable) {
            if (!isBriefReadStateUnsupported(error)) throw error
            withContext(Dispatchers.IO) { repository.markBriefRead(agentId, briefId) }
            if (state.value.session?.scopeKey == scopeKey) mutableState.update {
                it.copy(readBriefIds = it.readBriefIds + (agentId to briefId), readBriefsLoaded = true)
            }
        }
    }

    fun returnToConnectionAddress() {
        if (state.value.busy) return
        resetConnectionAddress(state.value.baseUrl, state.value.allowInsecureHttp)
    }

    fun browserLoginHandled() = mutableState.update { it.copy(browserLoginUrl = null) }

    fun reportBrowserLoginFailure() =
        mutableState.update { it.copy(error = "无法打开浏览器，请确认已安装浏览器后重试") }

    fun continueLogin() {
        val before = state.value
        if (before.busy || before.phase !in setOf(AppPhase.SignedOut, AppPhase.AddingNetwork)) return
        if (before.authenticationMethod != null) return
        val baseUrl = runCatching { normalizeAddress(before.baseUrl, before.allowInsecureHttp) }
            .getOrElse { error ->
                mutableState.update { it.copy(error = humanError(error)) }
                return
            }
        val generation = ++authenticationProbeGeneration
        mutableState.update { it.copy(busy = true, error = null, statusMessage = "正在检查服务器登录方式…") }
        authenticationProbeJob = viewModelScope.launch {
            try {
                val method = withContext(Dispatchers.IO) {
                    repository.authenticationMethod(baseUrl, before.allowInsecureHttp)
                }
                if (generation != authenticationProbeGeneration ||
                    state.value.phase != before.phase || state.value.baseUrl != before.baseUrl ||
                    state.value.allowInsecureHttp != before.allowInsecureHttp) return@launch
                mutableState.update {
                    it.copy(busy = false, baseUrl = baseUrl, authenticationMethod = method, statusMessage = null)
                }
                if (method == run.holon.android.sdk.HolonAuthenticationMethod.Oidc) {
                    val url = startOidcLogin()
                    mutableState.update { it.copy(browserLoginUrl = url) }
                }
            } catch (error: kotlinx.coroutines.CancellationException) {
                throw error
            } catch (error: Exception) {
                if (generation != authenticationProbeGeneration) return@launch
                mutableState.update {
                    it.copy(busy = false, error = authenticationMethodHumanError(error), statusMessage = null)
                }
            }
        }
    }

    fun login() {
        if (state.value.authenticationMethod != run.holon.android.sdk.HolonAuthenticationMethod.LocalToken) return
        login(null)
    }

    fun startOidcLogin(): String? {
        val before = state.value
        if (before.busy || before.phase !in setOf(AppPhase.SignedOut, AppPhase.AddingNetwork)) return null
        if (before.authenticationMethod != run.holon.android.sdk.HolonAuthenticationMethod.Oidc) return null
        val baseUrl =
            runCatching { normalizeAddress(before.baseUrl, before.allowInsecureHttp) }
                .getOrElse { error ->
                    mutableState.update { it.copy(error = humanError(error)) }
                    return null
                }
        val state = UUID.randomUUID().toString().replace("-", "")
        val proof = run.holon.android.sdk.NativeLoginProof.create()
        runCatching { nativeProofStore.write("oidc-login-proof", proof.verifier) }.getOrElse {
            mutableState.update { state -> state.copy(error = "安全存储暂时不可用，请重试") }
            return null
        }
        oidcPreferences.edit {
            putString("state", state)
            putString("base_url", baseUrl)
            putBoolean("allow_insecure_http", before.allowInsecureHttp)
            putLong("started_at", System.currentTimeMillis())
        }
        return nativeOidcLoginUrl(baseUrl, state, proof)
    }

    fun handleOidcCallback(uri: Uri): Boolean {
        if (uri.scheme != "run.holon.android" || uri.host != "oidc" || uri.path != "/callback") {
            return false
        }
        val expectedState = oidcPreferences.getString("state", null)
        val address = oidcPreferences.getString("base_url", null)
        val allowInsecureHttp = oidcPreferences.getBoolean("allow_insecure_http", false)
        val ticket = uri.getQueryParameter("ticket")
        val callbackState = uri.getQueryParameter("state")
        if (expectedState.isNullOrBlank() || expectedState != callbackState || address.isNullOrBlank()) {
            mutableState.update { it.copy(error = "OIDC 登录回调无效，请重新开始登录") }
            return true
        }
        val verifier = runCatching { nativeProofStore.read("oidc-login-proof") }.getOrElse {
            mutableState.update { state -> state.copy(error = "安全存储暂时不可用，请重试") }
            return true
        }
        val age = System.currentTimeMillis() - oidcPreferences.getLong("started_at", 0)
        oidcPreferences.edit { clear() }
        runCatching { nativeProofStore.clear("oidc-login-proof") }
        if (uri.getQueryParameter("code_challenge_method") != "S256") {
            mutableState.update { it.copy(error = "daemon 不支持安全的原生浏览器登录，请升级 daemon") }
            return true
        }
        if (verifier.isNullOrBlank() || age !in 0..600_000) {
            mutableState.update { it.copy(error = "OIDC 登录回调无效，请重新开始登录") }
            return true
        }
        if (ticket.isNullOrBlank() || ticket.length > 256) {
            mutableState.update { it.copy(error = "OIDC 登录票据无效，请重新开始登录") }
            return true
        }
        mutableState.update {
            it.copy(
                baseUrl = address,
                allowInsecureHttp = allowInsecureHttp,
            )
        }
        login(null, ticket, verifier)
        return true
    }

    private fun login(pairing: ScannedPairing?, nativeSessionTicket: String? = null, nativeVerifier: String? = null) {
        val before = state.value
        if (before.busy || before.phase !in setOf(AppPhase.SignedOut, AppPhase.AddingNetwork)) return
        if (pairing == null && nativeSessionTicket == null && before.token.isBlank()) {
            mutableState.update { it.copy(error = "请输入 token") }
            return
        }
        val tokenChars = pairing?.let { charArrayOf() } ?: before.token.toCharArray()
        sessionTransitionGeneration += 1
        mutableState.update { it.copy(busy = true, error = null, statusMessage = "正在安全登录…") }
        sessionResetBarrier.beginTransition()
        viewModelScope.launch {
            try {
                sessionResetBarrier.await()
            runCatching {
                withContext(Dispatchers.IO) {
                    val (session, roster) =
                        repository.login(
                            pairing?.address ?: before.baseUrl,
                            tokenChars,
                            pairing?.address?.startsWith("http://") ?: before.allowInsecureHttp,
                            pairing?.ticket,
                            nativeSessionTicket,
                            nativeVerifier,
                        )
                    Triple(session, roster, repository.networkProfiles())
                }
            }.onSuccess { (session, roster, profiles) ->
                transientFailures.reset()
                mutableState.value =
                    HolonUiState(
                        phase = AppPhase.Ready,
                        pendingShare = before.pendingShare,
                        queuedShares = before.queuedShares,
                        mainDestination =
                            if (before.phase == AppPhase.AddingNetwork) MainDestination.Settings
                            else MainDestination.Agents,
                        online = true,
                        lastSyncedAt = System.currentTimeMillis(),
                        session = session,
                        baseUrl = session.baseUrl,
                        networkProfiles = profiles,
                        agents = roster.agents,
                    )
                loadBriefReadStates()
                startLiveSync(roster.agents, roster.eventLogEpoch)
            }.onFailure { error ->
                tokenChars.fill('\u0000')
                mutableState.update {
                    it.copy(
                        busy = false,
                        token = "",
                        error = if (pairing != null) pairingHumanError(error) else humanError(error),
                        statusMessage = null,
                    )
                }
            }
            } finally {
                sessionResetBarrier.endTransition()
            }
        }
    }

    fun checkForUpdates() {
        if (state.value.phase != AppPhase.Ready || releaseUpdateJob?.isActive == true) return
        val startedAt = System.currentTimeMillis()
        mutableState.update {
            it.copy(updateState = it.updateState.copy(isChecking = true, result = null, showPrompt = false))
        }
        releaseUpdateJob = viewModelScope.launch {
            val result = releaseUpdateChecker.check(BuildConfig.VERSION_CODE.toLong())
            val successful = result.isSuccessfulCheck
            if (successful) {
                releaseUpdatePreferences.edit { putLong(releaseUpdatePreferenceKey, startedAt) }
            }
            mutableState.update {
                it.copy(
                    updateState = AndroidUpdateUiState(
                        isChecking = false,
                        result = result,
                        lastCheckedAt = if (successful) startedAt else it.updateState.lastCheckedAt,
                        showPrompt = result.hasUpdate,
                    ),
                )
            }
        }
    }

    fun dismissUpdatePrompt() {
        mutableState.update {
            it.copy(updateState = it.updateState.copy(showPrompt = false))
        }
    }

    fun requestUpdate() {
        mutableState.update {
            it.copy(updateState = it.updateState.copy(
                actionRequest = it.updateState.result ?: ReleaseUpdateResult.NoUpdate,
                showPrompt = false,
            ))
        }
    }

    fun consumeUpdateAction() {
        mutableState.update { it.copy(updateState = it.updateState.copy(actionRequest = null)) }
    }

    private fun maybeCheckForUpdates() {
        val lastCheck = releaseUpdatePreferences.getLong(releaseUpdatePreferenceKey, 0L)
        if (System.currentTimeMillis() - lastCheck >= RELEASE_UPDATE_CHECK_INTERVAL_MILLIS) {
            checkForUpdates()
        }
    }

    fun onForeground() {
        foreground = true
        if (state.value.phase != AppPhase.Ready || state.value.busy) return
        startLiveSync(state.value.agents)
        refresh(showProgress = false)
        maybeCheckForUpdates()
    }

    fun onBackground() {
        foreground = false
        val conversationLoadInProgress = conversationJob?.isActive == true
        conversationJob?.cancel()
        conversationJob = null
        if (conversationLoadInProgress) {
            mutableState.update { it.copy(busy = false) }
        }
        stopConversationStream()
        stopLiveSync()
    }

    override fun onCleared() {
        onBackground()
        super.onCleared()
    }

    fun refresh(showProgress: Boolean = true) {
        if (!foreground || state.value.phase != AppPhase.Ready || state.value.switchingNetworkId != null) return
        refreshConversationOnRoster = true
        if (showProgress) mutableState.update { it.copy(error = null) }
        rosterRefresh.request(showProgress)
    }

    private fun acceptRoster(session: ActiveSession, roster: HolonRosterSnapshot) {
        transientFailures.reset()
        val generation = liveSyncGeneration
        val refreshConversation = refreshConversationOnRoster || !state.value.online || state.value.session?.isOffline == true
        refreshConversationOnRoster = false
        mutableState.update {
            val scopeChanged = it.session?.scopeKey != session.scopeKey
            it.copy(
                session = session,
                agents = roster.agents,
                subagents = if (scopeChanged) emptyMap() else it.agentsState.reconcileSubagents(roster.agents, it.rosterRefreshing),
                rosterState = AgentRosterState.Synced,
                briefReadStates = if (scopeChanged) emptyMap() else it.briefReadStates,
                briefReadStatesLoaded = if (scopeChanged) false else it.briefReadStatesLoaded,
                readBriefIds = if (scopeChanged) emptyMap() else it.readBriefIds,
                readBriefsLoaded = if (scopeChanged) false else it.readBriefsLoaded,
                online = true,
                lastSyncedAt = System.currentTimeMillis(),
                error = null,
                statusMessage = null,
            )
        }
        loadBriefReadStates()
        startLiveSync(roster.agents, roster.eventLogEpoch)
        if (refreshConversation) state.value.selectedAgent?.let(::openAgent)
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.retryOutbox() }
            }.onSuccess {
                if (generation != liveSyncGeneration) return@onSuccess
                state.value.selectedAgent?.id?.let { agentId ->
                    runCatching { withContext(Dispatchers.IO) { repository.outbox(agentId) } }
                        .onSuccess { messages ->
                            if (generation == liveSyncGeneration && state.value.selectedAgent?.id == agentId) {
                                mutableState.update { it.copy(outbox = messages) }
                            }
                        }
                }
            }.onFailure {
                if (generation == liveSyncGeneration) handleRuntimeFailure(it)
            }
        }
    }

    private fun startLiveSync(
        agents: List<AgentSummary>,
        eventLogEpoch: String? = null,
        generation: Long = liveSyncGeneration,
    ) {
        // Stale-cursor recovery can arrive from an IO stream; loaders are UI-owned.
        if (Looper.myLooper() != Looper.getMainLooper()) {
            viewModelScope.launch { startLiveSync(agents, eventLogEpoch, generation) }
            return
        }
        if (!isCurrentLiveSync(foreground, state.value.phase, generation, liveSyncGeneration)) return
        if (eventLogEpoch != null && liveEventLogEpoch != null && liveEventLogEpoch != eventLogEpoch) {
            operatorPreviewLoader.reset()
            briefReadStateWriter.reset()
            mutableState.update { it.copy(operatorPreviews = emptyMap()) }
            agents.forEach { agent -> viewModelScope.launch { operatorPreviewLoader.request(agent.id) } }
        }
        eventLogEpoch?.let { liveEventLogEpoch = it }
        startSessionKeepAlive(generation)
        agents.filter { it.id !in state.value.operatorPreviews }.forEach { agent ->
            viewModelScope.launch { operatorPreviewLoader.request(agent.id) }
        }
        foregroundSync.start(generation)
    }


    private fun stopLiveSync() {
        rosterRefresh.reset()
        refreshConversationOnRoster = false
        operatorPreviewLoader.reset()
        briefReadStateWriter.reset()
        taskRefreshJob?.cancel()
        briefReadStateLoader.reset()
        sessionKeepAliveJob?.cancel()
        sessionKeepAliveJob = null
        foregroundSync.stop()
        liveRosterRefresh.stop()
    }

    private fun startSessionKeepAlive(generation: Long) {
        if (sessionKeepAliveJob?.isActive == true) return
        sessionKeepAliveJob =
            viewModelScope.launch(eventStreamIo) {
                while (
                    isActive &&
                        isCurrentLiveSync(
                            foreground,
                            state.value.phase,
                            generation,
                            liveSyncGeneration,
                        )
                ) {
                    try {
                        delay(SESSION_KEEPALIVE_INTERVAL_MILLIS)
                        if (
                            !isActive ||
                                !isCurrentLiveSync(
                                    foreground,
                                    state.value.phase,
                                    generation,
                                    liveSyncGeneration,
                                )
                        ) {
                            break
                        }
                        withContext(Dispatchers.IO) {
                            repository.keepSessionAlive()
                        }
                    } catch (_: CancellationException) {
                        break
                    } catch (error: Throwable) {
                        if (error.isAuthenticationFailure() || error is SessionScopeChangedException) {
                            withContext(Dispatchers.Main) { handleRuntimeFailure(error) }
                            break
                        }
                    }
                }
            }
    }

    private fun invalidateLiveSync(): Long {
        liveSyncGeneration += 1
        closeSource()
        operatorPreviewLoader.reset()
        briefReadStateWriter.reset()
        taskRefreshJob?.cancel()
        mutableState.update { it.copy(operatorPreviews = emptyMap(), tasks = emptyList(), selectedTask = null, taskOutput = null, tasksError = null) }
        briefLoader.reset()
        briefScope = null
        resetActivityDetail()
        readingCache.clear()
        artifactJob?.cancel()
        stopConversationStream()
        stopLiveSync()
        conversationJob?.cancel()
        conversationJob = null
        briefReadStateLoader.reset()
        briefReadStateScope = null
        rosterRefresh.reset()
        return liveSyncGeneration
    }

    fun openAgent(agent: AgentSummary) {
        if (state.value.enqueueing || state.value.switchingNetworkId != null) return
        val sameAgentBeforeLoad = state.value.selectedAgent?.id == agent.id
        if (!sameAgentBeforeLoad) rememberConversation()
        val savedReading = if (!sameAgentBeforeLoad) readingCache["${state.value.session?.scopeKey}:${agent.id}"] else null
        if (!sameAgentBeforeLoad) {
            closeSource()
            taskRefreshJob?.cancel()
            taskRefreshPending = false
            artifactJob?.cancel()
            briefLoader.reset()
            briefScope = null
            resetActivityDetail()
        }
        conversationJob?.cancel()
        stopConversationStream()
        val selectionGeneration = conversationSyncGeneration
        val expectedScope = state.value.session?.scopeKey
        fun isCurrentSelection(): Boolean =
            selectionGeneration == conversationSyncGeneration &&
                state.value.session?.scopeKey == expectedScope &&
                state.value.selectedAgent?.id == agent.id
        mutableState.update { original ->
            val current = savedReading?.restore(original, agent) ?: original
            val sameConversation = current.selectedAgent?.id == agent.id
            current.copy(
                selectedAgent = agent,
                conversation = current.conversation.takeIf { sameConversation },
                conversationSyncState = current.conversationSyncState.takeIf { sameConversation }
                    ?: ConversationSyncState.Reconnecting,
                conversationLastSyncedAt = current.conversationLastSyncedAt.takeIf { sameConversation },
                olderTurns = current.olderTurns.takeIf { sameConversation }.orEmpty(),
                historyBeforeCursor = current.historyBeforeCursor.takeIf { sameConversation },
                hasOlderTurns = sameConversation && current.hasOlderTurns,
                historyBusy = false,
                outbox = current.outbox.takeIf { sameConversation }.orEmpty(),
                draft = current.draft.takeIf { sameConversation }.orEmpty(),
                attachments = current.attachments.takeIf { sameConversation }.orEmpty(),
                agentSection = current.agentSection.takeIf { sameConversation } ?: AgentSection.Results,
                briefs = current.briefs.takeIf { sameConversation }.orEmpty(),
                briefLoads = current.briefLoads.takeIf { sameConversation }.orEmpty(),
                fullScreenTurn = sameConversation && current.fullScreenTurn,
                selectedBrief = current.selectedBrief.takeIf { sameConversation },
                briefOriginWork = current.briefOriginWork.takeIf { sameConversation },
                workOriginBrief = current.workOriginBrief.takeIf { sameConversation },
                planFile = current.planFile.takeIf { sameConversation },
                fileLinkOrigin = current.fileLinkOrigin.takeIf { sameConversation },
                selectedTurn = current.selectedTurn.takeIf { sameConversation },
                conversationDetail = current.conversationDetail.takeIf { sameConversation },
                olderActivitiesBusy = false,
                olderActivitiesLoaded = sameConversation && current.olderActivitiesLoaded,
                selectedActivity = current.selectedActivity.takeIf { sameConversation },
                selectedToolExecution = current.selectedToolExecution.takeIf { sameConversation },
                workItems = current.workItems.takeIf { sameConversation }.orEmpty(),
                workItemsLimit = current.workItemsLimit.takeIf { sameConversation } ?: 30,
                workItemsHasMore = sameConversation && current.workItemsHasMore,
                workItemsLoadingMore = false,
                selectedWorkItem = current.selectedWorkItem.takeIf { sameConversation },
                tasks = current.tasks.takeIf { sameConversation }.orEmpty(),
                tasksBusy = sameConversation && current.tasksBusy,
                selectedTask = current.selectedTask.takeIf { sameConversation },
                taskOutput = current.taskOutput.takeIf { sameConversation },
                tasksError = null,
                workspaces = current.workspaces.takeIf { sameConversation }.orEmpty(),
                selectedWorkspace = current.selectedWorkspace.takeIf { sameConversation },
                workspaceDirectory = current.workspaceDirectory.takeIf { sameConversation },
                workspaceBusy = !sameConversation || current.workspaceBusy,
                preparedArtifact = current.preparedArtifact.takeIf { sameConversation },
                busy = true,
                error = null,
            )
        }
        val loadComposerRevision = ComposerRevision(draftRevision, attachmentRevision)
        conversationJob =
            viewModelScope.launch {
                runCatching {
                    withContext(Dispatchers.IO) { repository.conversation(agent) }
                }.onSuccess { bundle ->
                    if (!isCurrentSelection()) return@onSuccess
                    mutableState.update {
                        val keepHistory = it.conversation?.eventLogEpoch == bundle.snapshot.eventLogEpoch &&
                            it.conversation?.runtimeId == bundle.snapshot.runtimeId
                        it.copy(
                            conversation = bundle.snapshot,
                            briefs = it.briefs.takeIf { keepHistory }.orEmpty(),
                            olderTurns = it.olderTurns.takeIf { keepHistory }.orEmpty(),
                            historyBeforeCursor = if (keepHistory && it.olderTurns.isNotEmpty()) it.historyBeforeCursor else bundle.snapshot.nextBeforeCursor,
                            hasOlderTurns = if (keepHistory && it.olderTurns.isNotEmpty()) it.hasOlderTurns else bundle.snapshot.hasMore,
                            outbox = bundle.outbox,
                            busy = false,
                            conversationSyncState = ConversationSyncState.Reconnecting,
                            conversationLastSyncedAt = System.currentTimeMillis(),
                        ).withRestoredComposer(
                            bundle, loadComposerRevision, ComposerRevision(draftRevision, attachmentRevision),
                            preserveExisting = sameAgentBeforeLoad,
                        )
                    }
                    hydrateBriefs(agent, bundle.snapshot)
                    loadAgentWorkspace(agent)
                    startConversationStream(agent, bundle.snapshot.snapshotCursor)
                }.onFailure { error ->
                    if (error is CancellationException) return@onFailure
                    if (!isCurrentSelection()) return@onFailure
                    if ((error.isAuthenticationFailure()) ||
                        error is SessionScopeChangedException
                    ) {
                        handleRuntimeFailure(error)
                        return@onFailure
                    }
                    val cached = runCatching {
                        withContext(Dispatchers.IO) { repository.cachedConversation(agent.id) }
                    }.getOrNull()
                    if (!isCurrentSelection()) return@onFailure
                    if (cached != null) {
                        mutableState.update {
                            it.copy(
                                conversation = cached.snapshot,
                                outbox = cached.outbox,
                                busy = false,
                                conversationSyncState = ConversationSyncState.Cached,
                                conversationLastSyncedAt = System.currentTimeMillis(),
                            ).withRestoredComposer(
                                cached, loadComposerRevision, ComposerRevision(draftRevision, attachmentRevision),
                                preserveExisting = sameAgentBeforeLoad,
                            )
                        }
                        if (foreground) startConversationStream(agent, cached.snapshot.snapshotCursor)
                    } else {
                        handleRuntimeFailure(error)
                        if (foreground && state.value.phase == AppPhase.Ready) startConversationStream(agent, null)
                    }
                }
            }
    }

    fun closeConversation() {
        if (state.value.enqueueing) return
        closeSource()
        artifactJob?.cancel()
        rememberConversation()
        briefLoader.reset()
        briefScope = null
        conversationJob?.cancel()
        resetActivityDetail()
        taskRefreshJob?.cancel()
        stopConversationStream()
        mutableState.update {
            it.copy(
                selectedAgent = null,
                conversation = null,
                conversationSyncState = ConversationSyncState.Cached,
                conversationLastSyncedAt = null,
                olderTurns = emptyList(),
                historyBeforeCursor = null,
                hasOlderTurns = false,
                historyBusy = false,
                outbox = emptyList(),
                draft = "",
                attachments = emptyList(),
                agentSection = AgentSection.Results,
                briefs = emptyMap(),
                briefLoads = emptyMap(),
                fullScreenTurn = false,
                briefOriginWork = null,
                workOriginBrief = null,
                selectedBrief = null,
                selectedTurn = null,
                conversationDetail = null,
                olderActivitiesBusy = false,
                olderActivitiesLoaded = false,
                selectedActivity = null,
                selectedToolExecution = null,
                reportTarget = null,
                reportCategory = null,
                reportDescription = "",
                reportSubmitting = false,
                reportError = null,
                preparedArtifact = null,
                fileLinkOrigin = null,
                workItems = emptyList(),
                workItemsLimit = 30,
                workItemsHasMore = false,
                workItemsLoadingMore = false,
                selectedWorkItem = null,
                tasks = emptyList(),
                tasksBusy = false,
                tasksError = null,
                selectedTask = null,
                taskOutput = null,
                planFile = null,
                workspaces = emptyList(),
                selectedWorkspace = null,
                workspaceDirectory = null,
                detailBusy = false,
                workItemsBusy = false,
                workspaceBusy = false,
                error = null,
            )
        }
    }

    fun loadModelCatalog(refresh: Boolean = false) {
        if (state.value.modelBusy) return
        mutableState.update { it.copy(modelBusy = true, modelError = null) }
        viewModelScope.launch {
            runCatching {
                repository.modelCatalog(refresh)
            }.onSuccess { catalog ->
                mutableState.update { it.copy(modelCatalog = catalog, modelBusy = false) }
            }.onFailure { error ->
                mutableState.update {
                    it.copy(modelBusy = false, modelError = humanError(error))
                }
            }
        }
    }

    fun setAgentModel(model: String, reasoningEffort: String?) {
        val agent = state.value.selectedAgent ?: return
        if (state.value.modelBusy) return
        mutableState.update { it.copy(modelBusy = true, modelError = null) }
        viewModelScope.launch {
            runCatching {
                repository.setAgentModel(agent.id, model, reasoningEffort)
            }.onSuccess { result ->
                updateAgentModel(agent.id, result.effectiveModel ?: model, "agent_override", model, reasoningEffort)
                mutableState.update { it.copy(modelBusy = false, statusMessage = "模型已更新") }
            }.onFailure { error ->
                mutableState.update {
                    it.copy(modelBusy = false, modelError = humanError(error))
                }
            }
        }
    }

    fun clearAgentModel() {
        val agent = state.value.selectedAgent ?: return
        if (state.value.modelBusy) return
        mutableState.update { it.copy(modelBusy = true, modelError = null) }
        viewModelScope.launch {
            runCatching {
                repository.clearAgentModel(agent.id)
            }.onSuccess { result ->
                updateAgentModel(agent.id, result.effectiveModel ?: agent.effectiveModel, "runtime_default", null, null)
                mutableState.update { it.copy(modelBusy = false, statusMessage = "已恢复 Auto 模型") }
            }.onFailure { error ->
                mutableState.update {
                    it.copy(modelBusy = false, modelError = humanError(error))
                }
            }
        }
    }

    fun setAgentAcpModel(modelId: String?) {
        val agent = state.value.selectedAgent ?: return
        if (state.value.modelBusy || agent.acpModel == null) return
        mutableState.update { it.copy(modelBusy = true, modelError = null) }
        viewModelScope.launch {
            runCatching {
                repository.setAgentAcpModel(agent.id, modelId)
                repository.refreshAgentAcpModels(agent.id)
                repository.refreshSessionAndRoster()
            }.onSuccess { (_, roster) ->
                acceptRoster(state.value.session ?: return@onSuccess, roster)
                mutableState.update { it.copy(modelBusy = false, statusMessage = "ACP 模型已更新") }
            }.onFailure { error ->
                mutableState.update { it.copy(modelBusy = false, modelError = humanError(error)) }
            }
        }
    }

    fun setAgentAcpThinkingLevel(thinkingLevel: String?) {
        val agent = state.value.selectedAgent ?: return
        if (state.value.modelBusy || agent.acpModel == null) return
        mutableState.update { it.copy(modelBusy = true, modelError = null) }
        viewModelScope.launch {
            runCatching {
                repository.setAgentAcpThinkingLevel(agent.id, thinkingLevel)
                repository.refreshAgentAcpModels(agent.id)
                repository.refreshSessionAndRoster()
            }.onSuccess { (_, roster) ->
                acceptRoster(state.value.session ?: return@onSuccess, roster)
                mutableState.update { it.copy(modelBusy = false, statusMessage = "ACP 思考级别已更新") }
            }.onFailure { error ->
                mutableState.update { it.copy(modelBusy = false, modelError = humanError(error)) }
            }
        }
    }

    fun refreshAgentAcpModels() {
        val agent = state.value.selectedAgent ?: return
        if (state.value.modelBusy || agent.acpModel == null) return
        mutableState.update { it.copy(modelBusy = true, modelError = null) }
        viewModelScope.launch {
            runCatching {
                repository.refreshAgentAcpModels(agent.id)
                repository.refreshSessionAndRoster()
            }.onSuccess { (_, roster) ->
                acceptRoster(state.value.session ?: return@onSuccess, roster)
                mutableState.update { it.copy(modelBusy = false) }
            }.onFailure { error ->
                mutableState.update { it.copy(modelBusy = false, modelError = humanError(error)) }
            }
        }
    }

    private fun updateAgentModel(agentId: String, effectiveModel: String, source: String, override: String?, effort: String?) {
        mutableState.update { current ->
            val updated = current.agents.map { agent ->
                if (agent.id == agentId) agent.copy(
                    effectiveModel = effectiveModel,
                    modelSource = source,
                    overrideModel = override,
                    overrideReasoningEffort = effort,
                ) else agent
            }
            current.copy(
                agents = updated,
                selectedAgent = updated.firstOrNull { it.id == agentId } ?: current.selectedAgent,
            )
        }
    }

    fun updateDraft(value: String) {
        val agent = state.value.selectedAgent ?: return
        draftRevision++
        mutableState.update { it.copy(draft = value) }
        draftSaveJobs.remove(agent.id)?.cancel()
        draftSaveJobs[agent.id] =
            viewModelScope.launch(Dispatchers.IO) { repository.saveDraft(agent.id, value) }
    }

    fun offerShare(share: PendingAgentShare) {
        mutableState.update {
            if (it.pendingShare == null) it.copy(pendingShare = share, shareError = null)
            else it.copy(queuedShares = it.queuedShares + share)
        }
    }

    fun shareTraceWithAgent() {
        val session = state.value.session ?: return
        if (state.value.phase != AppPhase.Ready) return
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) {
                    val file = traceRecorder.export()
                    val context = getApplication<Application>()
                    val uri = FileProvider.getUriForFile(context, "${context.packageName}.files", file)
                    PendingAgentShare(
                        text = ui("请分析附件中的 Android Trace。"),
                        files = listOf(SharedFile(uri, file.name, file.length(), "application/x-ndjson")),
                        fromTrace = true,
                        sourceScopeKey = session.scopeKey,
                    )
                }
            }.onSuccess { share ->
                if (state.value.session?.scopeKey == session.scopeKey) offerShare(share)
            }
                .onFailure { error -> mutableState.update { it.copy(error = humanError(error)) } }
        }
    }

    fun updateShareText(text: String) {
        mutableState.update { it.copy(pendingShare = it.pendingShare?.copy(text = text), shareError = null) }
    }

    fun dismissShare() {
        if (state.value.shareSending) return
        mutableState.update(::nextShare)
    }

    private fun nextShare(state: HolonUiState): HolonUiState =
        state.copy(
            pendingShare = state.queuedShares.firstOrNull(),
            queuedShares = state.queuedShares.drop(1),
            shareSending = false,
            shareError = null,
        )

    fun sendShare(agent: AgentSummary) {
        val before = state.value
        val share = before.pendingShare ?: return
        val session = before.session ?: return
        if (before.phase != AppPhase.Ready || before.shareSending || agent.id !in before.agents.map(AgentSummary::id)) return
        if (share.sourceScopeKey != null && share.sourceScopeKey != session.scopeKey) {
            mutableState.update { it.copy(shareError = "此 Trace 属于其他连接，请重新导出") }
            return
        }
        mutableState.update { it.copy(shareSending = true, shareError = null) }
        viewModelScope.launch {
            val staged = mutableListOf<StagedAttachment>()
            val result = runCatching {
                withContext(Dispatchers.IO) {
                    share.files.forEach { file ->
                        staged += repository.stageAttachment(
                            uri = file.uri,
                            existingAttachments = staged,
                            promptText = share.text,
                        )
                    }
                    check(state.value.session?.scopeKey == session.scopeKey) { "登录身份已变化，请重新分享" }
                    repository.enqueue(agent.id, share.text, staged, clearComposer = false)
                }
            }
            result.onSuccess { pending ->
                mutableState.update {
                    nextShare(it).copy(statusMessage = "分享已加入发送队列")
                }
                openAgent(agent)
                runCatching { withContext(Dispatchers.IO) { repository.deliverOutbox(pending) } }
                    .onSuccess { if (state.value.phase == AppPhase.Ready) refresh(showProgress = false) }
                    .onFailure(::handleRuntimeFailure)
            }.onFailure { error ->
                withContext(Dispatchers.IO) { staged.forEach(repository::discardAttachment) }
                mutableState.update { it.copy(shareSending = false, shareError = humanError(error)) }
            }
        }
    }

    fun addAttachment(uri: Uri, preferredKind: String? = null) {
        val before = state.value
        val agent = before.selectedAgent ?: return
        if (before.stagingAttachment || before.enqueueing) return
        mutableState.update { it.copy(stagingAttachment = true, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) {
                    val attachment = repository.stageAttachment(
                        uri = uri,
                        preferredKind = preferredKind,
                        existingAttachments = before.attachments,
                        promptText = before.draft,
                    )
                    try {
                        repository.saveComposerAttachments(agent.id, before.attachments + attachment)
                    } catch (error: Throwable) {
                        repository.discardAttachment(attachment)
                        throw error
                    }
                    attachment
                }
            }.onSuccess { attachment ->
                attachmentRevision++
                mutableState.update {
                    it.copy(
                        attachments = if (it.selectedAgent?.id == agent.id) it.attachments + attachment else it.attachments,
                        stagingAttachment = false,
                        error = null,
                    )
                }
            }.onFailure { error -> mutableState.update { it.copy(stagingAttachment = false, error = humanError(error)) } }
        }
    }

    fun removeAttachment(index: Int) {
        if (state.value.stagingAttachment || state.value.enqueueing) return
        val agentId = state.value.selectedAgent?.id ?: return
        val removed = state.value.attachments.getOrNull(index)
        attachmentRevision++
        mutableState.update { current ->
            current.copy(attachments = current.attachments.filterIndexed { i, _ -> i != index })
        }
        removed?.let {
            val remaining = state.value.attachments
            composerSaveJobs[agentId] = viewModelScope.launch(Dispatchers.IO) {
                runCatching {
                    repository.saveComposerAttachments(agentId, remaining)
                    repository.discardAttachment(it)
                }.onFailure { error -> mutableState.update { state -> state.copy(error = humanError(error)) } }
            }
        }
    }

    fun send() {
        val current = state.value
        val agent = current.selectedAgent ?: return
        if (current.enqueueing || current.stagingAttachment) return
        if (current.draft.isBlank() && current.attachments.isEmpty()) return
        val text = current.draft
        val attachments = current.attachments
        val requestId = UUID.randomUUID().toString()
        val pendingDraftSave = draftSaveJobs[agent.id]
        val pendingComposerSave = composerSaveJobs[agent.id]
        val sentDraftRevision = draftRevision
        val sentScope = current.session?.scopeKey
        val sendLease = repository.sessions.capture()
        if (sendLease.session.scopeKey != sentScope) return
        mutableState.update { it.copy(enqueueing = true, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) {
                    pendingDraftSave?.join()
                    pendingComposerSave?.join()
                    repository.enqueue(agent.id, text, attachments, requestId, lease = sendLease)
                }
            }.onSuccess { pending ->
                if (draftSaveJobs[agent.id] === pendingDraftSave) {
                    draftSaveJobs.remove(agent.id)
                }
                if (composerSaveJobs[agent.id] === pendingComposerSave) {
                    composerSaveJobs.remove(agent.id)
                }
                if (repository.sessions.current === sendLease) {
                    mutableState.update { value ->
                        value.withEnqueuedMessage(pending, draftRevision == sentDraftRevision, attachments)
                    }
                }
                runCatching {
                    withContext(Dispatchers.IO) { repository.deliverOutbox(pending) }
                }.onSuccess sentSuccess@{ sent ->
                    if (state.value.session?.scopeKey != sentScope) return@sentSuccess
                    mutableState.update { value ->
                        value.copy(
                            outbox = value.outbox.map {
                                if (it.requestId == sent.requestId) sent else it
                            },
                        )
                    }
                    if (state.value.selectedAgent?.id == agent.id && conversationSync?.isActive != true) {
                        startConversationStream(agent, state.value.conversation?.snapshotCursor)
                    }
                }.onFailure(::handleRuntimeFailure)
            }.onFailure { error ->
                if (repository.sessions.current === sendLease) {
                    mutableState.update { it.withEnqueueFailure(sentScope, agent.id, error) }
                }
            }
        }
    }

    fun retryMessage(message: OutboxEntity) {
        val current = state.value
        val agent = current.selectedAgent ?: return
        if (current.enqueueing || message.agentId != agent.id ||
            message.state !in setOf("failed", "unknown") ||
            current.outbox.none { it.requestId == message.requestId }
        ) return
        mutableState.update {
            it.copy(
                enqueueing = true,
                outbox = it.outbox.map { pending ->
                    if (pending.requestId == message.requestId) pending.copy(state = "sending", error = null) else pending
                },
            )
        }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.deliverOutbox(message) }
            }.onSuccess { result ->
                mutableState.update { value ->
                    value.copy(
                        enqueueing = false,
                        outbox = value.outbox.map { if (it.requestId == result.requestId) result else it },
                    )
                }
                if (result.state == "received") refresh(showProgress = false)
            }.onFailure { error ->
                mutableState.update { value ->
                    value.copy(
                        enqueueing = false,
                        outbox = value.outbox.map { if (it.requestId == message.requestId) message else it },
                    )
                }
                handleRuntimeFailure(error)
            }
        }
    }

    fun editFailedMessage(message: OutboxEntity) {
        val current = state.value
        if (current.enqueueing || current.selectedAgent?.id != message.agentId || message.state != "failed") return
        if (current.draft.isNotBlank() || current.attachments.isNotEmpty()) {
            mutableState.update { it.copy(error = "输入框已有内容，请先发送或清空，再编辑失败消息") }
            return
        }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.editFailedOutbox(message) }
            }.onSuccess { attachments ->
                draftRevision++
                attachmentRevision++
                mutableState.update {
                    it.copy(
                        draft = message.text,
                        attachments = attachments,
                        outbox = it.outbox.filterNot { pending -> pending.requestId == message.requestId },
                        error = null,
                        statusMessage = "已移回输入框；修改后发送会使用新的请求 ID",
                    )
                }
            }.onFailure { error -> mutableState.update { it.copy(error = humanError(error)) } }
        }
    }

    fun removeFailedMessage(message: OutboxEntity) {
        val current = state.value
        if (current.enqueueing || current.selectedAgent?.id != message.agentId || message.state != "failed") return
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.removeFailedOutbox(message) }
            }.onSuccess {
                mutableState.update {
                    it.copy(
                        outbox = it.outbox.filterNot { pending -> pending.requestId == message.requestId },
                        statusMessage = "已从本机移除未发送消息",
                    )
                }
            }.onFailure { error -> mutableState.update { it.copy(error = humanError(error)) } }
        }
    }

    fun openBrief(briefId: String) {
        val agent = state.value.selectedAgent ?: return
        mutableState.update { it.copy(busy = true, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.brief(agent.id, briefId) }
            }.onSuccess { brief ->
                if (state.value.selectedAgent?.id == agent.id) {
                    mutableState.update {
                        it.copy(
                            selectedBrief = brief,
                            briefOriginWork = it.selectedWorkItem,
                            selectedWorkItem = null,
                            briefs = it.briefs + (brief.id to brief),
                            busy = false,
                        )
                    }
                }
            }.onFailure { error ->
                if (state.value.selectedAgent?.id == agent.id) handleRuntimeFailure(error)
            }
        }
    }

    fun closeBrief() = mutableState.update {
        it.copy(selectedBrief = null, preparedArtifact = null, selectedWorkItem = it.briefOriginWork, briefOriginWork = null)
    }

    fun selectAgentSection(section: AgentSection) {
        if (artifactJob?.isActive == true) clearPreparedArtifact()
        resetActivityDetail()
        mutableState.update {
            it.copy(
                agentSection = section,
                selectedBrief = null,
                briefOriginWork = null,
                workOriginBrief = null,
                fullScreenTurn = false,
                selectedTurn = null,
                conversationDetail = null,
                olderActivitiesBusy = false,
                olderActivitiesLoaded = false,
                selectedActivity = null,
                selectedToolExecution = null,
                reportTarget = null,
                reportCategory = null,
                reportDescription = "",
                reportSubmitting = false,
                reportError = null,
                selectedWorkItem = null,
                selectedTask = null,
                taskOutput = null,
                planFile = null,
                preparedArtifact = null,
                fileLinkOrigin = null,
            )
        }
        if (section == AgentSection.Work) refreshTasks()
    }

    fun inspectSource(turn: HolonConversationTurn) {
        val input = canonicalTriggerInput(turn) ?: return
        loadSource(turn.id, input)
    }

    fun retrySource() {
        val source = state.value.sourceInspection ?: return
        if (!source.loading) loadSource(source.turnId, source.input)
    }

    fun closeSource() {
        sourceInspectionJob?.cancel()
        sourceRequestId++
        mutableState.update { it.copy(conversationState = it.conversationState.copy(sourceInspection = null)) }
    }

    private fun loadSource(turnId: String, input: run.holon.android.sdk.HolonTurnInput) {
        val current = state.value
        val agent = current.selectedAgent ?: return
        val lease = repository.sessions.current ?: return
        val scope = SourceInspectionScope(current.session?.scopeKey, agent.id, agent.incarnation,
            current.conversation?.runtimeId, current.conversation?.eventLogEpoch)
        val previous = current.sourceInspection
        if (previous?.loading == true && previous.scope == scope && previous.input.messageId == input.messageId) return
        sourceInspectionJob?.cancel()
        val request = SourceInspection(scope, turnId, input, ++sourceRequestId,
            loading = current.online, failure = if (current.online) null else SourceFailure.Offline)
        mutableState.update { it.copy(conversationState = it.conversationState.copy(sourceInspection = request)) }
        if (!current.online) return
        fun isCurrent(value: HolonUiState = state.value): Boolean = repository.sessions.current === lease &&
            value.sourceInspection?.requestId == request.requestId &&
            scope.matches(value.session, value.selectedAgent, value.conversation)
        sourceInspectionJob = viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.messageBatch(agent.id, listOf(input.messageId)) }
            }.onSuccess { batch ->
                if (!isCurrent()) return@onSuccess
                val message = batch.messages.firstOrNull { it.id == input.messageId && it.agentId == agent.id }
                val failure = when {
                    message != null -> null
                    input.messageId in batch.missingMessageIds -> SourceFailure.Missing
                    else -> SourceFailure.Unavailable
                }
                mutableState.update {
                    if (!isCurrent(it)) it else it.copy(conversationState = it.conversationState.copy(
                        sourceInspection = request.copy(loading = false, message = message, failure = failure)))
                }
            }.onFailure { error ->
                if (error is CancellationException || !isCurrent()) return@onFailure
                val failure = when ((error as? HolonHttpException)?.statusCode) {
                    401 -> SourceFailure.Unauthorized
                    403 -> SourceFailure.Forbidden
                    404 -> SourceFailure.Missing
                    else -> if (error !is HolonHttpException && error.isTransientNetworkFailure()) SourceFailure.Offline else SourceFailure.Unavailable
                }
                mutableState.update {
                    if (!isCurrent(it)) it else it.copy(conversationState = it.conversationState.copy(
                        sourceInspection = request.copy(loading = false, failure = failure)))
                }
            }
        }
    }

    fun openTurn(turn: HolonConversationTurn) {
        val agent = state.value.selectedAgent ?: return
        resetActivityDetail()
        mutableState.update {
            it.copy(
                selectedTurn = turn,
                fullScreenTurn = false,
                conversationDetail = null,
                olderActivitiesBusy = false,
                olderActivitiesLoaded = false,
                selectedActivity = null,
                selectedToolExecution = null,
                detailBusy = true,
                error = null,
            )
        }
        scheduleTurnDetailRefresh(agent, turn.id, immediate = true)
    }

    fun setTurnFullScreen(fullScreen: Boolean) = mutableState.update { it.copy(fullScreenTurn = fullScreen) }

    fun loadOlderTurns() {
        val current = state.value
        val agent = current.selectedAgent ?: return
        val before = current.historyBeforeCursor ?: return
        if (!current.hasOlderTurns || current.historyBusy) return
        val epoch = current.conversation?.eventLogEpoch
        mutableState.update { it.copy(historyBusy = true, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.olderConversation(agent.id, before) }
            }.onSuccess { page ->
                if (state.value.selectedAgent?.id == agent.id && state.value.conversation?.eventLogEpoch == epoch) {
                    if (page.eventLogEpoch != epoch) {
                        mutableState.update { it.copy(historyBusy = false, error = "会话记录已重置，请刷新后重试") }
                        return@onSuccess
                    }
                    mutableState.update {
                        val newerIds = it.conversation?.turns.orEmpty().mapTo(mutableSetOf(), HolonConversationTurn::id)
                        val older = run.holon.android.sdk.mergeConversationTurns(it.olderTurns, page.turns)
                            .filterNot { turn -> turn.id in newerIds }
                        it.copy(
                            olderTurns = older,
                            historyBeforeCursor = page.nextBeforeCursor,
                            hasOlderTurns = page.hasMore,
                            historyBusy = false,
                        )
                    }
                    hydrateBriefs(agent, page)
                }
            }.onFailure { error ->
                mutableState.update { it.copy(historyBusy = false) }
                handleRuntimeFailure(error)
            }
        }
    }

    fun loadOlderActivities() {
        val current = state.value
        val agent = current.selectedAgent ?: return
        val turnId = current.selectedTurn?.id ?: return
        val detail = current.conversationDetail ?: return
        if (!detail.hasMore || detail.nextBeforeCursor == null || current.olderActivitiesBusy) return
        val generation = activityOpenGeneration
        val expectedScope = current.session?.scopeKey
        activityRepairJob?.cancel()
        activityRepairJob = null
        olderActivitiesJob?.cancel()
        mutableState.update { it.copy(olderActivitiesBusy = true, error = null) }
        fun isCurrentPage(): Boolean =
            activityOpenGeneration == generation &&
                state.value.session?.scopeKey == expectedScope &&
                state.value.selectedAgent?.id == agent.id &&
                state.value.selectedTurn?.id == turnId
        olderActivitiesJob = viewModelScope.launch {
            activityPageMutex.withLock {
                if (!isCurrentPage()) return@withLock
                val activeDetail = state.value.conversationDetail
                val before = activeDetail?.takeIf { it.hasMore }?.nextBeforeCursor
                if (before == null) {
                    mutableState.update { it.copy(olderActivitiesBusy = false) }
                    return@withLock
                }
                runCatching {
                    withContext(Dispatchers.IO) { repository.conversationDetail(agent.id, turnId, before) }
                }.onSuccess { page ->
                    if (!isCurrentPage()) return@onSuccess
                    if (activeDetail?.eventLogEpoch != page.eventLogEpoch) {
                        mutableState.update { it.copy(olderActivitiesBusy = false, error = "执行记录已重置，请重新打开本轮过程") }
                        return@onSuccess
                    }
                    mutableState.update {
                        val latest = it.conversationDetail ?: return@update it.copy(olderActivitiesBusy = false)
                        val repair = it.activityPageRepair
                        if (repair != null) {
                            val advanced = repair.append(before, page)
                                ?: return@update it.copy(olderActivitiesBusy = false)
                            return@update it.copy(
                                conversationDetail = advanced.display(),
                                activityPageRepair = advanced.takeUnless { it.covered },
                                olderActivitiesBusy = false,
                            )
                        }
                        val activities = mergeModelActivityPage(page.activities, latest.activities, keepOlder = true)
                        it.copy(
                            conversationDetail = latest.copy(
                                activities = activities,
                                coverageKind = if (page.coverageKind != "complete") page.coverageKind else latest.coverageKind,
                                coverageReason = page.coverageReason ?: latest.coverageReason,
                                hasMore = page.hasMore,
                                nextBeforeCursor = page.nextBeforeCursor,
                            ),
                            olderActivitiesBusy = false,
                            olderActivitiesLoaded = true,
                        )
                    }
                    startActivityPageRepair(agent, turnId, expectedScope, generation)
                }.onFailure { error ->
                    if (error is CancellationException || !isCurrentPage()) return@onFailure
                    mutableState.update { it.copy(olderActivitiesBusy = false) }
                    handleRuntimeFailure(error)
                }
            }
        }
    }

    fun closeTurn() {
        resetActivityDetail()
        mutableState.update {
            it.copy(
                selectedTurn = null,
                fullScreenTurn = false,
                conversationDetail = null,
                olderActivitiesBusy = false,
                olderActivitiesLoaded = false,
                selectedActivity = null,
                selectedToolExecution = null,
                reportTarget = null,
                reportCategory = null,
                reportDescription = "",
                reportSubmitting = false,
                reportError = null,
                detailBusy = false,
            )
        }
    }

    fun inspectActivity(activity: HolonConversationActivity) {
        val agent = state.value.selectedAgent ?: return
        val toolId = activity.toolExecutionId
        mutableState.update {
            it.copy(
                selectedActivity = activity,
                selectedToolExecution = null,
                detailBusy = toolId != null,
                error = null,
            )
        }
        if (toolId == null) return
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.toolExecution(agent.id, toolId) }
            }.onSuccess { detail ->
                if (state.value.selectedActivity?.id == activity.id) {
                    mutableState.update { it.copy(selectedToolExecution = detail, detailBusy = false) }
                }
            }.onFailure { error ->
                mutableState.update { it.copy(detailBusy = false, error = humanError(error)) }
            }
        }
    }

    fun closeActivity() =
        mutableState.update { it.copy(selectedActivity = null, selectedToolExecution = null, detailBusy = false) }

    fun beginContentReport(target: ContentReportTarget) {
        mutableState.update {
            it.copy(
                reportTarget = target,
                reportCategory = null,
                reportDescription = "",
                reportSubmitting = false,
                reportError = null,
                error = null,
            )
        }
    }

    fun selectReportCategory(category: HolonContentReportCategory) =
        mutableState.update { it.copy(reportCategory = category, reportError = null) }

    fun updateReportDescription(value: String) =
        mutableState.update { it.copy(reportDescription = normalizeContentReportDescription(value)) }

    fun dismissContentReport() =
        mutableState.update {
            it.copy(
                reportTarget = null,
                reportCategory = null,
                reportDescription = "",
                reportSubmitting = false,
                reportError = null,
            )
        }

    fun submitContentReport() {
        val current = state.value
        val target = current.reportTarget ?: return
        if (current.reportSubmitting) return
        val category =
            current.reportCategory
                ?: run {
                    mutableState.update { it.copy(reportError = "请选择举报原因") }
                    return
                }
        val description = current.reportDescription.trim().ifEmpty { null }
        val clientRequestId = UUID.randomUUID().toString()
        mutableState.update { it.copy(reportSubmitting = true, reportError = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) {
                    repository.createContentReport(target, category, description, clientRequestId)
                }
            }.onSuccess {
                mutableState.update {
                    it.copy(
                        reportTarget = null,
                        reportCategory = null,
                        reportDescription = "",
                        reportSubmitting = false,
                        reportError = null,
                        statusMessage = "举报已提交，感谢反馈",
                    )
                }
            }.onFailure { error ->
                if (error is CancellationException) throw error
                mutableState.update { it.copy(reportSubmitting = false, reportError = contentReportError(error)) }
            }
        }
    }

    fun openWorkItem(item: HolonWorkItemSnapshot) {
        val agent = state.value.selectedAgent ?: return
        mutableState.update { it.copy(selectedWorkItem = item, planFile = null, workItemsBusy = true, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.workItem(agent.id, item.workItemId) }
            }.onSuccess { detail ->
                if (state.value.selectedWorkItem?.workItemId == item.workItemId) {
                    mutableState.update { it.copy(selectedWorkItem = detail, workItemsBusy = false) }
                }
            }.onFailure { error ->
                mutableState.update { it.copy(workItemsBusy = false, error = humanError(error)) }
            }
        }
    }

    fun refreshTasks() {
        val current = state.value
        val agentId = current.selectedAgent?.id ?: return
        val scopeKey = current.session?.scopeKey ?: return
        if (!foreground || current.phase != AppPhase.Ready) return
        taskRefreshPending = true
        if (taskRefreshJob?.isActive == true) return
        mutableState.update { it.copy(tasksBusy = true) }
        taskRefreshJob = viewModelScope.launch {
            while (taskRefreshPending) {
                taskRefreshPending = false
                delay(200)
                try {
                    val tasks = withContext(Dispatchers.IO) { repository.tasks(agentId) }
                    if (state.value.session?.scopeKey != scopeKey || state.value.selectedAgent?.id != agentId) return@launch
                    mutableState.update { it.copy(tasks = tasks, tasksError = null) }
                    val selected = state.value.selectedTask
                    val detail = selected?.let { withContext(Dispatchers.IO) { repository.task(agentId, it.taskId) } }
                    if (state.value.session?.scopeKey != scopeKey || state.value.selectedAgent?.id != agentId) return@launch
                    mutableState.update { latest -> latest.copy(tasksBusy = false,
                        selectedTask = if (latest.selectedTask?.taskId == selected?.taskId) detail else latest.selectedTask) }
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (error: Throwable) {
                    if (state.value.session?.scopeKey != scopeKey || state.value.selectedAgent?.id != agentId) return@launch
                    if (error.isAuthenticationFailure() || error is SessionScopeChangedException) handleRuntimeFailure(error)
                    else mutableState.update { it.copy(tasksBusy = false, tasksError = humanError(error)) }
                }
            }
        }
    }

    fun openTask(task: HolonTaskSnapshot) {
        mutableState.update { it.copy(selectedTask = task, taskOutput = null, tasksError = null, selectedWorkItem = null, planFile = null, workOriginBrief = null) }
        refreshTasks()
    }

    fun closeTask() = mutableState.update { it.copy(selectedTask = null, taskOutput = null, tasksError = null) }

    fun loadTaskOutput() {
        val current = state.value
        val agentId = current.selectedAgent?.id ?: return
        val taskId = current.selectedTask?.taskId ?: return
        val scopeKey = current.session?.scopeKey ?: return
        mutableState.update { it.copy(tasksBusy = true, tasksError = null) }
        viewModelScope.launch {
            try {
                val output = withContext(Dispatchers.IO) { repository.taskOutput(agentId, taskId) }
                if (state.value.session?.scopeKey == scopeKey && state.value.selectedAgent?.id == agentId && state.value.selectedTask?.taskId == taskId)
                    mutableState.update { it.copy(taskOutput = output, tasksBusy = false) }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (error: Throwable) {
                if (state.value.session?.scopeKey != scopeKey || state.value.selectedAgent?.id != agentId || state.value.selectedTask?.taskId != taskId) return@launch
                if (error.isAuthenticationFailure() || error is SessionScopeChangedException) handleRuntimeFailure(error)
                else mutableState.update { it.copy(tasksBusy = false, tasksError = humanError(error)) }
            }
        }
    }

    fun openRelatedWorkItem(workItemId: String) {
        val agent = state.value.selectedAgent ?: return
        if (state.value.busy) return
        mutableState.update { it.copy(busy = true, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.workItem(agent.id, workItemId) }
            }.onSuccess { detail ->
                if (state.value.selectedAgent?.id == agent.id) {
                    mutableState.update {
                        it.copy(
                            selectedWorkItem = detail,
                            workOriginBrief = it.selectedBrief,
                            selectedBrief = null,
                            planFile = null,
                            busy = false,
                        )
                    }
                }
            }.onFailure { error ->
                if (state.value.selectedAgent?.id == agent.id) {
                    mutableState.update { it.copy(busy = false, error = humanError(error)) }
                }
            }
        }
    }

    fun openWorkItemPlan() {
        val agent = state.value.selectedAgent ?: return
        val item = state.value.selectedWorkItem ?: return
        val plan = item.planArtifact ?: return
        if (state.value.workItemsBusy) return
        mutableState.update { it.copy(workItemsBusy = true, planFile = null, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.prepareWorkItemPlan(agent.id, plan) }
            }.onSuccess { file ->
                if (state.value.selectedAgent?.id == agent.id && state.value.selectedWorkItem?.workItemId == item.workItemId) {
                    mutableState.update { it.copy(planFile = file, workItemsBusy = false) }
                }
            }.onFailure { error ->
                mutableState.update { it.copy(workItemsBusy = false) }
                if ((error.isAuthenticationFailure()) ||
                    error is SessionScopeChangedException
                ) {
                    handleRuntimeFailure(error)
                } else {
                    mutableState.update { it.copy(error = "无法打开计划：${humanError(error)}") }
                }
            }
        }
    }

    fun closePlanFile() = mutableState.update { it.copy(planFile = null) }

    fun closeWorkItem() = mutableState.update { it.copy(selectedWorkItem = null, planFile = null, selectedBrief = it.workOriginBrief, workOriginBrief = null) }

    fun loadMoreWorkItems() {
        val current = state.value
        val agent = current.selectedAgent ?: return
        if (!current.workItemsHasMore || current.workItemsLoadingMore) return
        val nextLimit = current.workItemsLimit + 50
        mutableState.update { it.copy(workItemsLoadingMore = true, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.workItems(agent.id, nextLimit) }
            }.onSuccess { items ->
                if (state.value.selectedAgent?.id == agent.id) {
                    mutableState.update {
                        it.copy(
                            workItems = items,
                            workItemsLimit = nextLimit,
                            workItemsHasMore = items.size > it.workItems.size && items.size >= nextLimit,
                            workItemsLoadingMore = false,
                        )
                    }
                }
            }.onFailure { error ->
                mutableState.update { it.copy(workItemsLoadingMore = false, error = humanError(error)) }
            }
        }
    }

    fun selectWorkspace(workspace: HolonWorkspace) {
        mutableState.update {
            it.copy(
                selectedWorkspace = workspace,
                workspaceDirectory = null,
                preparedArtifact = null,
                workspaceBusy = true,
                error = null,
            )
        }
        browseWorkspace(workspace, "")
    }

    fun openMessageFile(reference: MessageFileReference) {
        val agentId = state.value.selectedAgent?.id ?: return
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.resolveFileReference(reference.reference) }
            }.onSuccess { result ->
                if (state.value.selectedAgent?.id != agentId) return@onSuccess
                when (result) {
                    is HolonFileReferenceResult.Unresolved -> mutableState.update {
                        it.copy(error = "文件无法打开：${result.message}")
                    }
                    is HolonFileReferenceResult.Resolved -> {
                        val location = result.location
                        if (location.kind !in setOf("file", "directory")) {
                            mutableState.update { it.copy(error = "不支持的文件类型：${location.kind}") }
                            return@onSuccess
                        }
                        val workspace = state.value.workspaces.firstOrNull {
                            it.workspaceId == location.workspaceId && it.executionRootId == location.executionRootId
                        } ?: HolonWorkspace(
                            workspaceId = location.workspaceId,
                            alias = null,
                            label = location.workspaceId,
                            isActive = false,
                            executionRootId = location.executionRootId,
                            projectionKind = location.rootKind,
                        )
                        val directory = if (location.kind == "directory") location.path else location.path.substringBeforeLast('/', "")
                        mutableState.update {
                            it.copy(
                                fileLinkOrigin = it.fileLinkOrigin ?: FileLinkOrigin(
                                    section = it.agentSection,
                                    brief = it.selectedBrief,
                                    turn = it.selectedTurn,
                                    activity = it.selectedActivity,
                                    workItem = it.selectedWorkItem,
                                    planFile = it.planFile,
                                    workspace = it.selectedWorkspace,
                                    directory = it.workspaceDirectory,
                                ),
                                agentSection = AgentSection.Files,
                                selectedBrief = null,
                                selectedTurn = null,
                                selectedActivity = null,
                                selectedWorkItem = null,
                                planFile = null,
                                preparedArtifact = null,
                                selectedWorkspace = workspace,
                                workspaces = if (workspace in it.workspaces) it.workspaces else it.workspaces + workspace,
                                workspaceDirectory = null,
                                workspaceBusy = true,
                                error = null,
                                statusMessage = if (reference.fragment != null) "已打开文件；段落定位暂不可用" else null,
                            )
                        }
                        browseWorkspace(workspace, directory)
                        if (location.kind == "file") {
                            viewModelScope.launch {
                                runCatching {
                                    withContext(Dispatchers.IO) { repository.prepareWorkspaceFile(workspace, location.path) }
                                }.onSuccess { artifact ->
                                    if (state.value.selectedAgent?.id == agentId && state.value.fileLinkOrigin != null &&
                                        state.value.agentSection == AgentSection.Files && state.value.selectedWorkspace == workspace
                                    ) {
                                        mutableState.update { it.copy(preparedArtifact = artifact, workspaceBusy = false) }
                                    }
                                }.onFailure { error ->
                                    if (state.value.fileLinkOrigin != null) {
                                        if (error.isAuthenticationFailure()) handleRuntimeFailure(error)
                                        else mutableState.update { it.copy(workspaceBusy = false, error = humanError(error)) }
                                    }
                                }
                            }
                        }
                    }
                }
            }.onFailure { error ->
                if (state.value.selectedAgent?.id != agentId) return@onFailure
                if (error.isAuthenticationFailure()) handleRuntimeFailure(error)
                else mutableState.update { it.copy(error = humanError(error)) }
            }
        }
    }

    fun openWorkspaceEntry(name: String, directory: Boolean) {
        val workspace = state.value.selectedWorkspace ?: return
        val currentPath = state.value.workspaceDirectory?.path.orEmpty().trim('/')
        val path = listOf(currentPath, name).filter(String::isNotBlank).joinToString("/")
        if (directory) {
            mutableState.update { it.copy(workspaceBusy = true, preparedArtifact = null, error = null) }
            browseWorkspace(workspace, path)
        } else {
            mutableState.update { it.copy(workspaceBusy = true, preparedArtifact = null, error = null) }
            viewModelScope.launch {
                runCatching {
                    withContext(Dispatchers.IO) { repository.prepareWorkspaceFile(workspace, path) }
                }.onSuccess { artifact ->
                    mutableState.update { it.copy(preparedArtifact = artifact, workspaceBusy = false) }
                }.onFailure { error ->
                    mutableState.update { it.copy(workspaceBusy = false, error = humanError(error)) }
                }
            }
        }
    }

    fun navigateWorkspaceUp() {
        val workspace = state.value.selectedWorkspace ?: return
        val currentPath = state.value.workspaceDirectory?.path.orEmpty().trim('/')
        if (currentPath.isEmpty()) return
        val parent = currentPath.substringBeforeLast('/', "")
        navigateWorkspaceTo(parent)
    }

    fun navigateWorkspaceTo(path: String) {
        val workspace = state.value.selectedWorkspace ?: return
        mutableState.update { it.copy(workspaceBusy = true, preparedArtifact = null, error = null) }
        browseWorkspace(workspace, path.trim('/'))
    }

    fun prepareArtifact(locator: String, name: String) {
        if (state.value.busy) return
        val originScope = state.value.session?.scopeKey
        val originAgent = state.value.selectedAgent?.id
        mutableState.update { it.copy(busy = true, error = null, preparedArtifact = null) }
        artifactJob = viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.prepareArtifact(locator, name) }
            }.onSuccess { artifact ->
                if (state.value.session?.scopeKey == originScope && state.value.selectedAgent?.id == originAgent) {
                    mutableState.update { it.copy(preparedArtifact = artifact, busy = false) }
                }
            }.onFailure { error ->
                if (error !is CancellationException && state.value.session?.scopeKey == originScope && state.value.selectedAgent?.id == originAgent) handleRuntimeFailure(error)
            }
        }
    }

    fun stopCurrentTurn() {
        val agent = state.value.selectedAgent ?: return
        val runId = agent.currentRunId ?: return
        if (state.value.abortingRun) return
        mutableState.update { it.copy(abortingRun = true, error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.abortCurrentRun(agent.id, runId) }
            }.onSuccess {
                mutableState.update { it.copy(abortingRun = false, statusMessage = "正在停止本轮…") }
                delay(250)
                refresh(showProgress = false)
            }.onFailure { error ->
                mutableState.update { it.copy(abortingRun = false, error = humanError(error)) }
            }
        }
    }

    fun clearPreparedArtifact() {
        val reading = artifactJob?.isActive == true
        artifactJob?.cancel()
        artifactJob = null
        mutableState.update { it.copy(preparedArtifact = null, busy = if (reading) false else it.busy) }
    }

    fun returnFromMessageFile() {
        val origin = state.value.fileLinkOrigin
        if (origin == null) {
            clearPreparedArtifact()
            return
        }
        workspaceBrowseJob?.cancel()
        mutableState.update {
            it.copy(
                agentSection = origin.section,
                selectedBrief = origin.brief,
                selectedTurn = origin.turn,
                selectedActivity = origin.activity,
                selectedWorkItem = origin.workItem,
                planFile = origin.planFile,
                selectedWorkspace = origin.workspace,
                workspaceDirectory = origin.directory,
                workspaceBusy = false,
                preparedArtifact = null,
                fileLinkOrigin = null,
                statusMessage = null,
            )
        }
    }

    fun saveArtifactToDevice(artifact: PreparedArtifact, destination: Uri) {
        mutableState.update { it.copy(statusMessage = "正在保存 ${artifact.fileName}…", error = null) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.saveArtifactToDevice(artifact, destination) }
            }.onSuccess {
                mutableState.update { it.copy(statusMessage = "已保存到设备：${artifact.fileName}") }
            }.onFailure { error ->
                mutableState.update {
                    it.copy(
                        statusMessage = null,
                        error = "保存失败：${humanError(error)}。所选位置可能留下不完整文件。",
                    )
                }
            }
        }
    }

    fun selectMainDestination(destination: MainDestination) {
        mutableState.update { it.copy(mainDestination = destination) }
    }

    fun handleSystemBack(): Boolean {
        val current = state.value
        when (current.backTarget(artifactJob?.isActive == true)) {
            BackTarget.Report -> if (!current.reportSubmitting) dismissContentReport()
            BackTarget.Share -> dismissShare()
            BackTarget.Artifact -> clearPreparedArtifact()
            BackTarget.AddingNetwork -> cancelAddNetwork()
            BackTarget.MessageFile -> returnFromMessageFile()
            BackTarget.Plan -> closePlanFile()
            BackTarget.Source -> closeSource()
            BackTarget.Activity -> closeActivity()
            BackTarget.FullScreenTurn -> setTurnFullScreen(false)
            BackTarget.Task -> closeTask()
            BackTarget.WorkItem -> closeWorkItem()
            BackTarget.Brief -> closeBrief()
            BackTarget.Folder -> navigateWorkspaceUp()
            BackTarget.Conversation -> selectAgentSection(AgentSection.Results)
            BackTarget.Agents -> if (current.selectedAgent != null) closeConversation() else selectMainDestination(MainDestination.Agents)
            BackTarget.Exit -> return false
        }
        return true
    }

    fun relogin() = endSession(keepCurrentHost = true)

    fun logout() = endSession(keepCurrentHost = false)

    private fun endSession(keepCurrentHost: Boolean) {
        if (state.value.enqueueing) return
        invalidateLiveSync()
        val nextBaseUrl = if (keepCurrentHost) state.value.baseUrl else defaultBaseUrl()
        mutableState.update { it.copy(busy = true, error = null) }
        viewModelScope.launch {
            val profiles = withContext(Dispatchers.IO) {
                repository.logout()
                repository.networkProfiles()
            }
            mutableState.value = HolonUiState(phase = AppPhase.SignedOut, baseUrl = nextBaseUrl, networkProfiles = profiles)
        }
    }

    fun clearError() = mutableState.update { it.copy(error = null, statusMessage = null) }

    private fun startConversationStream(
        agent: AgentSummary,
        after: String?,
        generation: Long = liveSyncGeneration,
    ) {
        stopConversationStream()
        val selectionGeneration = conversationSyncGeneration
        val expectedScope = state.value.session?.scopeKey
        fun isCurrent(): Boolean =
            isCurrentLiveSync(foreground, state.value.phase, generation, liveSyncGeneration) &&
                selectionGeneration == conversationSyncGeneration &&
                state.value.session?.scopeKey == expectedScope &&
                state.value.selectedAgent?.id == agent.id
        if (!isCurrent()) return
        conversationSync = ConversationSyncCoordinator(
            scope = viewModelScope,
            isCurrent = ::isCurrent,
            stream = { cursor, accept ->
                withContext(eventStreamIo) {
                    val opened = repository.openConversationStream(agent.id, cursor)
                    val connection = opened.connection
                    withOwnedConnection(connection) {
                        val admitted = withContext(Dispatchers.Main) {
                            if (isCurrent()) {
                                conversationStream = connection
                                true
                            } else false
                        }
                        if (!admitted) return@withOwnedConnection
                        try {
                            val seed = state.value.conversation ?: repository.conversation(agent, opened.lease).snapshot
                            repository.sessions.requireCurrent(opened.lease)
                            val reducer = run.holon.android.sdk.ConversationStreamReducer(seed)
                            for (event in connection.events()) {
                                val committed = reducer.accept(event) ?: continue
                                val bundle = repository.acceptConversation(agent, committed, opened.lease)
                                withContext(Dispatchers.Main) { accept(bundle) }
                            }
                        } finally {
                            if (conversationStream === connection) conversationStream = null
                        }
                    }
                }
            },
            snapshot = { fresh -> withContext(Dispatchers.IO) { repository.conversation(agent, freshWindow = fresh) } },
            cursorOf = { it.snapshot.snapshotCursor },
            onSnapshot = { bundle, fresh, live ->
                val previousSnapshot = state.value.conversation
                if (fresh || previousSnapshot?.eventLogEpoch != bundle.snapshot.eventLogEpoch ||
                    previousSnapshot?.runtimeId != bundle.snapshot.runtimeId
                ) resetActivityDetail()
                mutableState.update {
                    val keepHistory = !fresh && it.conversation?.eventLogEpoch == bundle.snapshot.eventLogEpoch &&
                        it.conversation?.runtimeId == bundle.snapshot.runtimeId
                    val selectedTurnId = it.selectedTurn?.id
                    it.copy(
                        conversation = bundle.snapshot,
                        briefs = it.briefs.takeIf { keepHistory }.orEmpty(),
                        olderTurns = it.olderTurns.takeIf { keepHistory }.orEmpty(),
                        historyBeforeCursor = if (keepHistory && it.olderTurns.isNotEmpty()) it.historyBeforeCursor else bundle.snapshot.nextBeforeCursor,
                        hasOlderTurns = if (keepHistory && it.olderTurns.isNotEmpty()) it.hasOlderTurns else bundle.snapshot.hasMore,
                        selectedTurn = selectedTurnId?.let { id -> bundle.snapshot.turns.firstOrNull { turn -> turn.id == id } }
                            ?: it.selectedTurn.takeIf { keepHistory },
                        conversationDetail = it.conversationDetail.takeIf { keepHistory },
                        olderActivitiesBusy = keepHistory && it.olderActivitiesBusy,
                        olderActivitiesLoaded = keepHistory && it.olderActivitiesLoaded,
                        outbox = bundle.outbox,
                        conversationLastSyncedAt = System.currentTimeMillis(),
                    )
                }
                state.value.selectedTurn?.id?.let { scheduleTurnDetailRefresh(agent, it) }
                hydrateBriefs(agent, bundle.snapshot)
            },
            onState = { next -> mutableState.update { it.copy(conversationSyncState = next) } },
            onFailure = ::handleRuntimeFailure,
            closeStream = {
                conversationStream?.close()
                conversationStream = null
            },
            trace = { name, error, hasCursor, attempt ->
                val http = error as? HolonHttpException
                traceRecorder.record(
                    state.value.session?.networkId?.let(TraceScope::Network) ?: TraceScope.Global,
                    if (error == null) TraceLevel.INFO else TraceLevel.WARN,
                    "conversation", name, statusCode = http?.statusCode,
                    attributes = mapOf(
                        "agent" to TraceRedactor.path("/api/agents/${agent.id}"),
                        "state" to state.value.conversationSyncState.name,
                        "generation" to selectionGeneration.toString(),
                        "cursorPresent" to hasCursor.toString(),
                        "resetAttempt" to attempt.toString(),
                        "errorCode" to http?.apiError?.code.orEmpty(),
                        "errorType" to error?.javaClass?.simpleName.orEmpty(),
                    ),
                )
            },
        ).also { it.start(after) }
    }

    private fun scheduleTurnDetailRefresh(
        agent: AgentSummary,
        turnId: String,
        immediate: Boolean = false,
    ) {
        val expectedScope = state.value.session?.scopeKey
        val generation = activityOpenGeneration
        detailRefresh.request(immediate) {
            refreshTurnDetail(agent, turnId, expectedScope, generation)
        }
    }

    private fun isOpenActivityDetail(agentId: String, turnId: String, scope: String?, generation: Long): Boolean =
        activityOpenGeneration == generation &&
            state.value.session?.scopeKey == scope &&
            state.value.selectedAgent?.id == agentId && state.value.selectedTurn?.id == turnId

    private suspend fun refreshTurnDetail(agent: AgentSummary, turnId: String, expectedScope: String?, generation: Long) {
        fun isStillOpen() = isOpenActivityDetail(agent.id, turnId, expectedScope, generation)
        if (!isStillOpen()) return
        runCatching {
            withContext(Dispatchers.IO) { repository.conversationDetail(agent.id, turnId) }
        }.onSuccess { detail ->
            activityPageMutex.withLock {
                if (!isStillOpen()) return@withLock
                val current = state.value
                val previous = current.conversationDetail?.takeIf { it.eventLogEpoch == detail.eventLogEpoch }
                val loaded = current.olderActivitiesLoaded && previous != null && detail.coverageKind == "complete"
                val displayed = previous?.activities.orEmpty()
                val tailIds = detail.activities.mapTo(hashSetOf(), HolonConversationActivity::id)
                val pendingRepair = current.activityPageRepair
                val repair = if (loaded && pendingRepair?.cursor != null) {
                    pendingRepair.updateTail(detail)
                } else if (loaded && (!detail.hasMore || needsOlderActivityRefresh(displayed, tailIds) ||
                        (detail.hasMore && displayed.isNotEmpty() && displayed.none { it.id in tailIds }))) {
                    ActivityPageRepair(detail, displayed)
                } else null
                if (current.olderActivitiesLoaded && !loaded) {
                    olderActivitiesJob?.cancel()
                    olderActivitiesJob = null
                }
                mutableState.update {
                    it.copy(
                        conversationDetail = repair?.display() ?: detail.copy(
                            activities = mergeModelActivityPage(displayed, detail.activities, loaded),
                            hasMore = if (loaded && previous != null) previous.hasMore else detail.hasMore,
                            nextBeforeCursor = if (loaded && previous != null) previous.nextBeforeCursor else detail.nextBeforeCursor,
                        ),
                        activityPageRepair = repair?.takeUnless { it.covered },
                        olderActivitiesLoaded = loaded,
                        olderActivitiesBusy = it.olderActivitiesBusy && (loaded || !current.olderActivitiesLoaded),
                        detailBusy = false,
                    )
                }
                startActivityPageRepair(agent, turnId, expectedScope, generation)
            }
        }.onFailure { error ->
            if (error !is CancellationException && isStillOpen()) {
                mutableState.update { it.copy(detailBusy = false, error = humanError(error)) }
            }
        }
    }

    /** Publish incremental pages off the manual paging lock; the next checkpoint or manual tap can retry. */
    private fun startActivityPageRepair(agent: AgentSummary, turnId: String, scope: String?, generation: Long) {
        if (activityRepairJob?.isActive == true || state.value.olderActivitiesBusy ||
            state.value.activityPageRepair?.cursor == null) return
        activityRepairJob = viewModelScope.launch {
            repairActivityPages(
                current = {
                    state.value.activityPageRepair.takeIf {
                        isOpenActivityDetail(agent.id, turnId, scope, generation) && !state.value.olderActivitiesBusy
                    }
                },
                load = { before -> withContext(Dispatchers.IO) { repository.conversationDetail(agent.id, turnId, before) } },
                publish = { updated ->
                    mutableState.update { it.copy(
                        conversationDetail = updated.display(),
                        activityPageRepair = updated.takeUnless { it.covered },
                    ) }
                },
            )
        }
    }

    private fun stopConversationStream() {
        conversationSyncGeneration++
        conversationSync?.stop()
        conversationSync = null
        conversationStream?.close()
        conversationStream = null
    }

    private fun hydrateBriefs(agent: AgentSummary, snapshot: HolonConversationSnapshot) {
        // Preload only the tail; visible rows request the rest without a fixed history cap.
        viewModelScope.launch {
            if (state.value.selectedAgent?.id == agent.id && state.value.conversation?.runtimeId == snapshot.runtimeId && state.value.conversation?.eventLogEpoch == snapshot.eventLogEpoch) {
                ensureBriefs(snapshot.turns.asReversed().flatMap(HolonConversationTurn::briefIds).distinct().take(3))
            }
        }
    }

    fun ensureBriefs(ids: List<String>, retry: Boolean = false) {
        val current = state.value
        val identity = "${current.session?.scopeKey}:${current.selectedAgent?.id}:${current.conversation?.eventLogEpoch}"
        if (identity != briefScope) {
            briefLoader.reset()
            briefScope = identity
            mutableState.update { it.copy(briefLoads = emptyMap()) }
        }
        briefLoader.request(ids.filterNot(current.briefs::containsKey), retry)
    }

    private fun loadAgentWorkspace(agent: AgentSummary) {
        refreshTasks()
        val activeWorkspace =
            agent.workspaceId?.let { workspaceId ->
                HolonWorkspace(
                    workspaceId = workspaceId,
                    alias = null,
                    label = agent.workspaceLabel?.trimEnd('/')?.substringAfterLast('/') ?: workspaceId,
                    isActive = true,
                    executionRootId = agent.executionRootId,
                    projectionKind = agent.workspaceProjectionKind,
                )
            }
        val previousWorkspace = state.value.selectedWorkspace
        val initialWorkspace = previousWorkspace ?: activeWorkspace
        val initialPath = state.value.workspaceDirectory?.path.orEmpty()
        mutableState.update {
            it.copy(
                workItemsBusy = true,
                workspaceBusy = true,
                workspaces = it.workspaces.ifEmpty { initialWorkspace?.let(::listOf).orEmpty() },
                selectedWorkspace = initialWorkspace,
            )
        }
        initialWorkspace?.let { browseWorkspace(it, initialPath) }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.workItems(agent.id, state.value.workItemsLimit) }
            }.onSuccess { items ->
                if (state.value.selectedAgent?.id == agent.id) {
                    mutableState.update {
                        it.copy(
                            workItems = items,
                            workItemsHasMore = items.size >= it.workItemsLimit,
                            workItemsBusy = false,
                        )
                    }
                }
            }.onFailure { mutableState.update { it.copy(workItemsBusy = false) } }
        }
        viewModelScope.launch {
            runCatching {
                withContext(Dispatchers.IO) { repository.workspaces(agent.id) }
            }.onSuccess { workspaces ->
                if (state.value.selectedAgent?.id == agent.id) {
                    val workspace = workspaces.firstOrNull {
                        it.workspaceId == previousWorkspace?.workspaceId && it.executionRootId == previousWorkspace?.executionRootId
                    } ?: workspaces.firstOrNull { it.isActive } ?: workspaces.firstOrNull()
                    val previous = state.value.selectedWorkspace
                    mutableState.update {
                        it.copy(
                            workspaces = workspaces,
                            selectedWorkspace = workspace,
                            workspaceBusy = workspace != null && (workspace != previous || it.workspaceDirectory == null),
                        )
                    }
                    if (workspace != null && workspace != previous) browseWorkspace(workspace, "")
                }
            }.onFailure {
                if (activeWorkspace == null) mutableState.update { it.copy(workspaceBusy = false) }
            }
        }
    }

    private fun browseWorkspace(workspace: HolonWorkspace, path: String) {
        workspaceBrowseJob?.cancel()
        val request =
            WorkspaceBrowseRequest(
                generation = ++workspaceBrowseGeneration,
                workspaceId = workspace.workspaceId,
                executionRootId = workspace.executionRootId,
                path = path,
            )
        workspaceBrowseRequest = request
        workspaceBrowseJob = viewModelScope.launch {
            executeWorkspaceBrowseRequest {
                withContext(Dispatchers.IO) { repository.browseWorkspace(workspace, path) }
            }.onSuccess { directory ->
                if (request.appliesTo(workspaceBrowseRequest, state.value.selectedWorkspace)) {
                    mutableState.update { it.copy(workspaceDirectory = directory, workspaceBusy = false) }
                }
            }.onFailure { error ->
                if (request.appliesTo(workspaceBrowseRequest, state.value.selectedWorkspace)) {
                    mutableState.update { it.copy(workspaceBusy = false, error = humanError(error)) }
                }
            }
        }
    }

    private fun handleRuntimeFailure(error: Throwable, sourceLease: SessionLease? = null) {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            viewModelScope.launch { handleRuntimeFailure(error, sourceLease) }
            return
        }
        if (error is CancellationException) return
        if (!repository.isCurrentFailure(error, sourceLease)) return
        val httpError = error as? HolonHttpException
        state.value.session?.networkId?.let { networkId ->
            if (httpError != null) {
                traceRecorder.record(
                    TraceScope.Network(networkId),
                    TraceLevel.WARN,
                    "http",
                    "http.request.failed",
                    statusCode = httpError.statusCode,
                    attributes = buildMap {
                        httpError.requestPath?.let { put("path", it) }
                        httpError.apiError?.code?.let { put("code", it) }
                        httpError.apiError?.context?.get("auth_reason_code")?.let {
                            put("auth_reason_code", it)
                        }
                        httpError.apiError?.domain?.let { put("domain", it) }
                    },
                )
            }
        }
        if (error.isAuthenticationFailure() ||
            error is SessionScopeChangedException
        ) {
            invalidateLiveSync()
            val resetGeneration = ++sessionTransitionGeneration
            mutableState.update {
                it.copy(
                    phase = AppPhase.SignedOut,
                    busy = false,
                    session = null,
                    selectedAgent = null,
                    conversation = null,
                    agents = emptyList(),
                    rosterState = AgentRosterState.NotLoaded,
                    error = "登录已失效，请重新登录",
                    statusMessage = null,
                )
            }
            sessionResetBarrier.schedule {
                withContext(Dispatchers.IO) { repository.logout() }
                val profiles = withContext(Dispatchers.IO) { repository.networkProfiles() }
                if (sessionTransitionGeneration == resetGeneration) {
                    mutableState.update { it.copy(networkProfiles = profiles) }
                }
            }
            return
        }
        if (error.isTransientNetworkFailure()) {
            // A single transport failure (slow server, brief hiccup) is not offline:
            // keep the current content and let the roster refresh retry with backoff.
            val offline = transientFailures.recordFailure()
            mutableState.update {
                it.copy(
                    busy = false,
                    online = if (offline) false else it.online,
                    error = null,
                    statusMessage = if (offline) TRANSIENT_NETWORK_STATUS_MESSAGE else TRANSIENT_NETWORK_RETRY_MESSAGE,
                )
            }
            if (foreground && state.value.phase == AppPhase.Ready) rosterRefresh.request()
            return
        }
        mutableState.update {
            it.copy(busy = false, online = if (error is HolonHttpException) it.online else false, error = humanError(error))
        }
    }

    companion object {
        fun factory(application: Application, container: AppContainer): ViewModelProvider.Factory =
            object : ViewModelProvider.Factory {
                @Suppress("UNCHECKED_CAST")
                override fun <T : ViewModel> create(modelClass: Class<T>): T =
                    HolonViewModel(application, container.repository, container.traceRecorder) as T
                @Suppress("UNCHECKED_CAST")
                override fun <T : ViewModel> create(modelClass: Class<T>, extras: CreationExtras): T =
                    HolonViewModel(application, container.repository, container.traceRecorder, extras.createSavedStateHandle()) as T
            }
    }
}

internal data class WorkspaceBrowseRequest(
    val generation: Long,
    val workspaceId: String,
    val executionRootId: String?,
    val path: String,
)

internal fun WorkspaceBrowseRequest.appliesTo(
    currentRequest: WorkspaceBrowseRequest?,
    selectedWorkspace: HolonWorkspace?,
): Boolean =
    currentRequest == this &&
        selectedWorkspace?.workspaceId == workspaceId &&
        selectedWorkspace.executionRootId == executionRootId

internal suspend fun <T> executeWorkspaceBrowseRequest(block: suspend () -> T): Result<T> =
    try {
        Result.success(block())
    } catch (error: CancellationException) {
        throw error
    } catch (error: Throwable) {
        Result.failure(error)
    }

private fun AgentProjectionEntity.toAgentSummary(): AgentSummary =
    AgentSummary(
        id = agentId,
        displayName = displayName,
        isDefault = false,
        registryStatus = "cached",
        runtimeStatus = "offline",
        effectiveModel = "",
        pending = pending,
        currentRunId = null,
        schedulingPosture = posture,
        waitingReason = waitingReason,
        latestBrief = latestBriefId?.let {
            run.holon.android.sdk.HolonLatestBrief(it, latestActivityAt.orEmpty(), latestBriefPreview.orEmpty(), null)
        },
    )

internal fun AgentSummary.needsReply(): Boolean =
    statusPresentation().kind == AgentStatusKind.NeedsInput

internal fun AgentSummary.hasUnreadBrief(readBriefIds: Map<String, String>): Boolean =
    latestBrief?.briefId?.let { it != readBriefIds[id] } ?: false

internal fun AgentSummary.unreadCount(readStates: Map<String, HolonBriefReadState>): Int =
    readStates[id]?.unreadCount ?: 0

private fun isBriefReadStateUnsupported(error: Throwable): Boolean =
    (error as? run.holon.android.sdk.HolonHttpException)?.statusCode in setOf(404, 405, 501)
