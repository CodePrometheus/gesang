package dev.gesang.app

import android.app.Application
import android.content.Context
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.gesang.app.ui.theme.ThemeMode
import dev.gesang.app.platform.Account
import dev.gesang.app.platform.MessagingEvents
import dev.gesang.app.platform.MessagingStore
import dev.gesang.app.platform.PushPhase
import dev.gesang.app.platform.PushProviderKind
import dev.gesang.app.platform.UnifiedPushSyncDecision
import dev.gesang.app.platform.resolveUnifiedPushSync
import dev.gesang.app.platform.SecureStore
import dev.gesang.app.platform.accountRecordKey
import dev.gesang.nativeclient.AuthorizationAttempt
import dev.gesang.nativeclient.Client
import dev.gesang.nativeclient.ClientException
import dev.gesang.nativeclient.DecisionCardView
import dev.gesang.nativeclient.DecisionResolveOutcome
import dev.gesang.nativeclient.DecisionStatusView
import dev.gesang.nativeclient.DistillMemoriesView
import dev.gesang.nativeclient.GoalPhase
import dev.gesang.nativeclient.GoalView
import dev.gesang.nativeclient.HubEventKindView
import dev.gesang.nativeclient.HubObservation
import dev.gesang.nativeclient.LearningAction
import dev.gesang.nativeclient.LearningSettingsChange
import dev.gesang.nativeclient.LearningView
import dev.gesang.nativeclient.LineageDocView
import dev.gesang.nativeclient.LiveView
import dev.gesang.nativeclient.MemoryCategoryView
import dev.gesang.nativeclient.MemoryRecordView
import dev.gesang.nativeclient.MemorySearchHitView
import dev.gesang.nativeclient.MemoryStatusView
import dev.gesang.nativeclient.ModelCatalogView
import dev.gesang.nativeclient.ModelSelectionView
import dev.gesang.nativeclient.ModelSettingsView
import dev.gesang.nativeclient.NodeView
import dev.gesang.nativeclient.PendingCommand
import dev.gesang.nativeclient.Permission
import dev.gesang.nativeclient.ReceiptState
import dev.gesang.nativeclient.RemoteSessionMessageView
import dev.gesang.nativeclient.RemoteSessionView
import dev.gesang.nativeclient.SessionAdapterView
import dev.gesang.nativeclient.SessionView
import dev.gesang.nativeclient.TranscriptEntryView
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

internal enum class Connection {
    CONNECTING,
    ONLINE,
    OFFLINE,
    SIGNED_OUT,
}

internal enum class ObservationConnection {
    CONNECTING,
    LIVE,
    OFFLINE,
}

/** Primary bottom navigation destinations for the multi-host command console. */
internal enum class HubTab {
    INBOX,
    FLEET,
    MEMORY,
    SETTINGS,
}

/** Sub-navigation segments inside the global Memory Hub screen. */
internal enum class MemorySegment {
    RULES,
    LINEAGE,
}

/** Stable composite identifier for a node-scoped remote session. */
internal data class RemoteSessionKey(val nodeId: String, val sessionId: String)

private data class NotificationDestination(val agentId: String, val goalId: String)

private const val UI_PREFS_NAME = "gesang_ui_prefs"
private const val THEME_MODE_KEY = "theme_mode"
private const val BIOMETRIC_KEY_ID_PREF = "biometric_key_id"
private const val BIOMETRIC_ENDPOINT_PREF = "biometric_endpoint"

internal data class AppState(
    val endpoint: String = "",
    val session: SessionView? = null,
    val connection: Connection = Connection.SIGNED_OUT,
    val themeMode: ThemeMode = ThemeMode.SYSTEM,
    val nodes: List<NodeView> = emptyList(),
    val remoteSessions: List<RemoteSessionView> = emptyList(),
    val decisions: List<DecisionCardView> = emptyList(),
    val uiBootstrapJson: String? = null,
    val uiBootstrapEtag: String? = null,
    val resolvingDecisions: Map<String, String> = emptyMap(),
    val decisionErrors: Map<String, Int> = emptyMap(),
    val hubObservation: ObservationConnection = ObservationConnection.CONNECTING,
    val hubLastEventId: String? = null,
    val selectedTab: HubTab = HubTab.INBOX,
    val focusedDecisionId: String? = null,
    val selectedTagFilter: String? = null,
    val onlineNodesOnly: Boolean = false,
    val selectedRemoteSession: RemoteSessionKey? = null,
    val remoteMessages: List<RemoteSessionMessageView> = emptyList(),
    val loadingRemoteMessages: Boolean = false,
    val sendingRemoteMessage: Boolean = false,
    val remoteDraft: String = "",
    val remoteSessionError: Int? = null,
    val spawningSession: Boolean = false,
    val spawnError: Int? = null,
    val revokingNodeId: String? = null,
    val memorySegment: MemorySegment = MemorySegment.RULES,
    val memories: List<MemoryRecordView> = emptyList(),
    val memorySearchQuery: String = "",
    val memorySearchHits: List<MemorySearchHitView>? = null,
    val memoryCategoryFilter: MemoryCategoryView? = null,
    val loadingMemories: Boolean = false,
    val distillingMemories: Boolean = false,
    val lastDistillSummary: DistillMemoriesView? = null,
    val revokingMemoryIds: Set<String> = emptySet(),
    val lineageDocs: List<LineageDocView> = emptyList(),
    val loadingLineage: Boolean = false,
    val otaAvailableVersionName: String? = null,
    val otaArtifactName: String? = null,
    val otaArtifactSha256: String? = null,
    val otaDownloading: Boolean = false,
    val otaMessageRes: Int? = null,
    val goals: List<GoalView> = emptyList(),
    val selectedGoalId: String? = null,
    val draft: String = "",
    val draftRevision: String = UUID.randomUUID().toString(),
    val loadingDraft: Boolean = false,
    val loadingGoal: Boolean = false,
    val busy: Boolean = false,
    val hasPending: Boolean = false,
    val error: Int? = null,
    val browserDestination: String? = null,
    val nextCursor: String? = null,
    val loadingGoals: Boolean = false,
    val pendingText: String? = null,
    val pendingRejected: Boolean = false,
    val transcript: List<TranscriptEntryView> = emptyList(),
    val live: LiveView? = null,
    val observation: ObservationConnection = ObservationConnection.CONNECTING,
    val observationError: Int? = null,
    val transcriptSynchronizedAtMs: Long? = null,
    val historyBefore: ULong? = null,
    val historyCursor: String? = null,
    val historyStarted: Boolean = false,
    val loadingHistory: Boolean = false,
    val learning: LearningView? = null,
    val loadingLearning: Boolean = false,
    val learningBusy: Boolean = false,
    val learningError: Int? = null,
    val pushPhase: PushPhase = PushPhase.OFF,
    val pushError: Int? = null,
    val modelCatalog: ModelCatalogView? = null,
    val modelSettings: ModelSettingsView? = null,
    val selectedModel: ModelSelectionView? = null,
    val loadingModels: Boolean = false,
    val modelsBusy: Boolean = false,
    val modelsError: Int? = null,
    val modelsSaved: Boolean = false,
) {
    val goal: GoalView?
        get() = goals.firstOrNull { it.goalId == selectedGoalId }
}

/** Device lifecycle owns observation and drafts, never the lifetime of cloud work. */
internal class AppViewModel(application: Application) : AndroidViewModel(application) {
    private val uiPrefs = application.getSharedPreferences(UI_PREFS_NAME, Context.MODE_PRIVATE)
    private val initialTheme =
        uiPrefs.getString(THEME_MODE_KEY, null)?.let { raw ->
            ThemeMode.entries.firstOrNull { it.name == raw }
        } ?: ThemeMode.SYSTEM
    private val stateFlow =
        MutableStateFlow(
            AppState(busy = true, connection = Connection.CONNECTING, themeMode = initialTheme)
        )
    val state = stateFlow.asStateFlow()
    private val store = SecureStore(application)
    private var account: Account? = null
    private var bootstrap: Job? = null
    private var client: Client? = null
    private var attempt: AuthorizationAttempt? = null
    private var attemptEndpoint: String? = null
    private fun clearActiveCommand() {
        activeCommand = null
        activeCommandText = null
        activeCommandDraftRevision = null
        activeCommandGoalId = null
    }

    private var activeCommand: PendingCommand? = null
    private var activeCommandText: String? = null
    private var activeCommandDraftRevision: String? = null
    private var activeCommandGoalId: String? = null
    private var synchronization: Job? = null
    private var focus: Job? = null
    private var authorizationJob: Job? = null
    private var goalObservation: Job? = null
    private var conversationObservation: Job? = null
    private var hubObservationJob: Job? = null
    private var activeHubStream: HubObservation? = null
    private var pushSynchronization: Job? = null
    private var pushDirty = false
    private var draftFocusKey: String? = null
    private var goalConnected = false
    private var conversationConnected = false
    private var goalObservationFailed = false
    private var conversationObservationFailed = false
    private var accountJob = SupervisorJob(viewModelScope.coroutineContext[Job])
    private var accountScope = CoroutineScope(viewModelScope.coroutineContext + accountJob)
    private var signingOut = false
    private var foreground = true
    private var exchangingAuthorization = false
    private var notificationDestination: NotificationDestination? = null
    private var pageLimit: ULong? = null
    private var memorySearchJob: Job? = null
    private val messaging = MessagingStore(application, store)

    init {
        viewModelScope.launch { MessagingEvents.changes.collect { synchronizePush() } }
        bootstrap = viewModelScope.launch {
            try {
                val pendingAuthorization = withContext(Dispatchers.IO) { store.authorization() }
                pendingAuthorization?.let {
                    try {
                        attempt =
                            Client(it.endpoint, null, BuildConfig.DEBUG)
                                .restoreAuthorization(it.encoded)
                        attemptEndpoint = it.endpoint
                    } finally {
                        it.encoded.fill(0)
                    }
                }
                account = withContext(Dispatchers.IO) { store.account() }
                account?.let {
                    client = Client(it.endpoint, it.tokens.accessToken, BuildConfig.DEBUG)
                    stateFlow.update { state ->
                        state.copy(endpoint = it.endpoint, connection = Connection.CONNECTING)
                    }
                    if (it.ownerId != null && it.agentId != null && it.synchronizedAtMs != null) {
                        val cachedSession =
                            SessionView(it.ownerId, it.agentId, null, null, it.synchronizedAtMs)
                        stateFlow.update { state -> state.copy(session = cachedSession) }
                        client?.let { current -> restoreLocalState(current, cachedSession) }
                        selectGoal(state.value.selectedGoalId)
                    }
                    refresh()
                }
            } catch (failure: Exception) {
                report(failure, R.string.error_storage)
            } finally {
                stateFlow.update {
                    it.copy(
                        busy = false,
                        connection = if (account == null) Connection.SIGNED_OUT else it.connection,
                    )
                }
            }
        }
    }

    fun editEndpoint(value: String) {
        stateFlow.update { it.copy(endpoint = value, error = null) }
    }

    fun beginSignIn() {
        if (state.value.busy || signingOut) return
        authorizationJob = viewModelScope.launch {
            stateFlow.update { it.copy(busy = true, error = null) }
            try {
                val endpoint = state.value.endpoint.trim()
                val candidate = Client(endpoint, null, BuildConfig.DEBUG)
                val authorization = candidate.beginAuthorization()
                val encoded = authorization.encode()
                try {
                    withContext(Dispatchers.IO) { store.saveAuthorization(endpoint, encoded) }
                } finally {
                    encoded.fill(0)
                }
                attempt = authorization
                attemptEndpoint = endpoint
                stateFlow.update { it.copy(browserDestination = authorization.authorizationUrl()) }
            } catch (failure: Exception) {
                report(failure)
            } finally {
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    fun browserOpened() {
        stateFlow.update { it.copy(browserDestination = null) }
    }

    fun browserUnavailable() {
        stateFlow.update { it.copy(error = R.string.error_browser_unavailable) }
    }

    fun completeSignIn(callback: String) {
        if (signingOut || exchangingAuthorization) return
        exchangingAuthorization = true
        authorizationJob =
            viewModelScope
                .launch {
                    bootstrap?.join()
                    val authorization = attempt
                    val endpoint = attemptEndpoint
                    if (authorization == null || endpoint == null) {
                        stateFlow.update { it.copy(error = R.string.error_authorization_lost) }
                        return@launch
                    }
                    stateFlow.update { it.copy(busy = true, error = null) }
                    try {
                        authorization.validateCallback(callback)
                        withContext(Dispatchers.IO) { store.clear("authorization") }
                        attempt = null
                        attemptEndpoint = null
                        val tokens = authorization.complete(callback)
                        val saved = Account(endpoint, tokens, authorization.configuration())
                        accountJob.cancelAndJoin()
                        withContext(Dispatchers.IO) { store.saveAccount(saved) }
                        account = saved
                        accountJob = SupervisorJob(viewModelScope.coroutineContext[Job])
                        accountScope = CoroutineScope(viewModelScope.coroutineContext + accountJob)
                        client = Client(endpoint, tokens.accessToken, BuildConfig.DEBUG)
                        clearActiveCommand()
                        stateFlow.value =
                            AppState(
                                endpoint = endpoint,
                                busy = true,
                                connection = Connection.CONNECTING,
                            )
                        refresh()
                    } catch (failure: Exception) {
                        report(failure)
                    } finally {
                        stateFlow.update { it.copy(busy = false) }
                    }
                }
                .also { job -> job.invokeOnCompletion { exchangingAuthorization = false } }
    }

    fun refresh() {
        if (synchronization?.isActive == true || signingOut) return
        synchronization = accountScope.launch {
            val current = client ?: return@launch
            stateFlow.update { it.copy(connection = Connection.CONNECTING, error = null) }
            try {
                val session =
                    try {
                        current.session()
                    } catch (failure: ClientException.AuthenticationRequired) {
                        refreshCredentials()
                        client?.session() ?: throw failure
                    }
                val activeClient = client ?: return@launch
                val previousOwner = account?.ownerId
                if (previousOwner != null && previousOwner != session.ownerId) {
                    throw ClientException.AuthenticationRequired()
                }
                account =
                    account?.copy(
                        ownerId = session.ownerId,
                        agentId = session.agentId,
                        synchronizedAtMs = session.synchronizedAtMs,
                    )
                withContext(Dispatchers.IO) { account?.let(store::saveAccount) }
                if (previousOwner != session.ownerId) {
                    stateFlow.update {
                        it.copy(goals = emptyList(), draft = "", selectedGoalId = null)
                    }
                    clearActiveCommand()
                }
                stateFlow.update { it.copy(session = session) }
                restoreLocalState(activeClient, session)
                if (previousOwner != session.ownerId) selectGoal(null)
                stateFlow.update { it.copy(connection = Connection.ONLINE, error = null) }
                pageLimit?.let { loadPage(activeClient, session, it, null, replace = true) }
                persistGoals(activeClient, session)
                reconcilePending()
                openNotificationDestination(session)
                state.value.selectedGoalId?.let(::selectGoal)
                refreshNotifications()
                refreshHub()
                startHubObservation()
                if (stateFlow.value.selectedRemoteSession != null) {
                    refreshRemoteMessages()
                }
            } catch (failure: Exception) {
                report(failure)
            }
        }
    }

    fun viewportCapacity(rows: ULong) {
        if (rows == 0uL || rows == pageLimit) return
        pageLimit = rows
        if (state.value.session != null && state.value.connection == Connection.ONLINE)
            loadMore(replace = true)
    }

    fun loadMore(replace: Boolean = false) {
        val current = client ?: return
        val session = state.value.session ?: return
        val limit = pageLimit ?: return
        if (state.value.loadingGoals) return
        val cursor = if (replace) null else state.value.nextCursor ?: return
        accountScope.launch {
            try {
                loadPage(current, session, limit, cursor, replace)
            } catch (failure: Exception) {
                report(failure)
            }
        }
    }

    private suspend fun loadPage(
        current: Client,
        session: SessionView,
        limit: ULong,
        start: String?,
        replace: Boolean,
    ) {
        stateFlow.update { it.copy(loadingGoals = true) }
        try {
            var cursor = start
            val seen = mutableSetOf<String>()
            start?.let(seen::add)
            var page: dev.gesang.nativeclient.GoalPageView
            do {
                page = current.goals(session.agentId, limit, cursor)
                cursor = page.cursor
                if (cursor != null && !seen.add(cursor)) error("The source cursor did not advance.")
            } while (page.goals.isEmpty() && cursor != null)
            stateFlow.update { old ->
                val retained =
                    if (replace) old.goals.filter { it.goalId == old.selectedGoalId } else old.goals
                val received = page.goals.mapTo(mutableSetOf()) { it.goalId }
                old.copy(
                    goals = retained.filterNot { it.goalId in received } + page.goals,
                    nextCursor = cursor,
                )
            }
            persistGoals(current, session)
        } finally {
            stateFlow.update { it.copy(loadingGoals = false) }
        }
    }

    private suspend fun refreshCredentials() {
        val saved = account ?: return
        val refresh = saved.tokens.refreshToken ?: return
        val current = client ?: return
        val tokens = current.refreshTokens(saved.configuration, refresh)
        val updated = saved.copy(tokens = tokens)
        withContext(Dispatchers.IO) { store.saveAccount(updated) }
        account = updated
        client = Client(updated.endpoint, tokens.accessToken, BuildConfig.DEBUG)
    }

    private suspend fun restoreLocalState(current: Client, session: SessionView) {
        // Cloud-only zero-local-storage build: business state lives exclusively on the Hub.
        stateFlow.update {
            it.copy(
                hasPending = activeCommand != null,
                pendingText = activeCommandText,
            )
        }
    }

    private suspend fun persistGoals(current: Client, session: SessionView) {
        // No-op in cloud-only zero-local-storage build.
    }

    fun selectGoal(goalId: String?) {
        focus?.cancel()
        goalObservation?.cancel()
        conversationObservation?.cancel()
        goalConnected = false
        conversationConnected = false
        goalObservationFailed = false
        conversationObservationFailed = false
        val changed = state.value.selectedGoalId != goalId
        val nextRevision = UUID.randomUUID().toString()
        val draftKey = key("draft:$goalId")
        val loadDraft = draftFocusKey != draftKey
        draftFocusKey = draftKey
        stateFlow.update {
            it.copy(
                selectedGoalId = goalId,
                draft = if (loadDraft) "" else it.draft,
                draftRevision = if (loadDraft) nextRevision else it.draftRevision,
                loadingDraft = false,
                loadingGoal = goalId != null && it.goals.none { goal -> goal.goalId == goalId },
                error = null,
                transcript = if (changed) emptyList() else it.transcript,
                live = if (changed) null else it.live,
                historyBefore = if (changed) null else it.historyBefore,
                historyCursor = if (changed) null else it.historyCursor,
                historyStarted = if (changed) false else it.historyStarted,
                observation = ObservationConnection.CONNECTING,
                observationError = null,
                transcriptSynchronizedAtMs = if (changed) null else it.transcriptSynchronizedAtMs,
            )
        }
        focus = accountScope.launch {
            try {
                val current = client
                val session = state.value.session
                if (
                    goalId != null &&
                        current != null &&
                        session != null &&
                        state.value.connection == Connection.ONLINE &&
                        foreground
                ) {
                    val goal = current.goal(session.agentId, goalId)
                    stateFlow.update {
                        it.copy(
                            goals =
                                it.goals.filterNot { previous -> previous.goalId == goalId } + goal
                        )
                    }
                    persistGoals(current, session)
                    startObserving(goal, session)
                }
            } catch (failure: Exception) {
                report(failure, R.string.error_storage)
                if (state.value.selectedGoalId == goalId)
                    stateFlow.update { it.copy(loadingDraft = false) }
            } finally {
                if (state.value.selectedGoalId == goalId)
                    stateFlow.update { it.copy(loadingGoal = false) }
            }
        }
    }

    private fun startObserving(goal: GoalView, session: SessionView) {
        if (!foreground) return
        goalObservation?.cancel()
        conversationObservation?.cancel()
        goalObservation = accountScope.launch {
            var retryDelay = 1_000L
            while (isActive && state.value.selectedGoalId == goal.goalId) {
                var observation: dev.gesang.nativeclient.GoalObservation? = null
                try {
                    observation = client?.observeGoal(session.agentId, goal.goalId) ?: return@launch
                    while (isActive) {
                        val next = observation.next()
                        retryDelay = 1_000L
                        goalConnected = true
                        goalObservationFailed = false
                        updateObservationConnection()
                        stateFlow.update {
                            it.copy(
                                goals =
                                    it.goals.filterNot { previous ->
                                        previous.goalId == next.goalId
                                    } + next
                            )
                        }
                    }
                } catch (failure: Exception) {
                    if (failure is CancellationException) throw failure
                    goalConnected = false
                    goalObservationFailed = true
                    updateObservationConnection()
                    if (!recoverObservation(failure)) return@launch
                } finally {
                    withContext(NonCancellable) {
                        observation?.disconnect()
                        observation?.close()
                    }
                }
                delay(retryDelay)
                retryDelay = (retryDelay * 2).coerceAtMost(30_000L)
            }
        }
        conversationObservation = accountScope.launch {
            var retryDelay = 1_000L
            while (isActive && state.value.selectedGoalId == goal.goalId) {
                var observation: dev.gesang.nativeclient.ConversationObservation? = null
                try {
                    observation =
                        client?.observeConversation(session.agentId, goal.conversationId)
                            ?: return@launch
                    while (isActive) {
                        val next = observation.next()
                        retryDelay = 1_000L
                        conversationConnected = true
                        conversationObservationFailed = false
                        stateFlow.update { old ->
                            val visible = next.visibleEntryIds.toSet()
                            val disconnectedWindow =
                                old.transcript.isNotEmpty() &&
                                    visible.isNotEmpty() &&
                                    old.transcript.none { it.entryId in visible }
                            val previous = if (disconnectedWindow) emptyList() else old.transcript
                            val received = next.entries.mapTo(mutableSetOf()) { it.entryId }
                            old.copy(
                                transcript =
                                    (previous.filterNot { it.entryId in received } + next.entries)
                                        .sortedBy { it.entryId },
                                live = next.live,
                                transcriptSynchronizedAtMs = next.synchronizedAtMs,
                                historyBefore =
                                    if (disconnectedWindow || !old.historyStarted) next.olderBefore
                                    else old.historyBefore,
                                historyStarted =
                                    if (disconnectedWindow) false else old.historyStarted,
                                historyCursor = if (disconnectedWindow) null else old.historyCursor,
                            )
                        }
                        if (
                            next.revision == 0uL ||
                                next.entries.isNotEmpty() ||
                                state.value.goal?.phase in
                                    setOf(GoalPhase.COMPLETED, GoalPhase.STOPPED, GoalPhase.FAILED)
                        )
                            queueTranscriptCache(state.value, next.entries)
                        updateObservationConnection()
                    }
                } catch (failure: Exception) {
                    if (failure is CancellationException) throw failure
                    conversationConnected = false
                    conversationObservationFailed = true
                    updateObservationConnection()
                    if (!recoverObservation(failure)) return@launch
                } finally {
                    withContext(NonCancellable) {
                        observation?.disconnect()
                        observation?.close()
                    }
                }
                delay(retryDelay)
                retryDelay = (retryDelay * 2).coerceAtMost(30_000L)
            }
        }
    }

    fun foreground() {
        foreground = true
        if (state.value.session != null) {
            refresh()
            startHubObservation()
        }
    }

    fun background() {
        foreground = false
        goalObservation?.cancel()
        conversationObservation?.cancel()
        stopHubObservation()
        stateFlow.update {
            it.copy(
                observation = ObservationConnection.OFFLINE,
                hubObservation = ObservationConnection.OFFLINE,
            )
        }
    }

    private fun updateObservationConnection() {
        val connected = goalConnected && conversationConnected
        stateFlow.update {
            it.copy(
                observation =
                    if (connected) ObservationConnection.LIVE
                    else if (goalObservationFailed || conversationObservationFailed)
                        ObservationConnection.OFFLINE
                    else ObservationConnection.CONNECTING,
                observationError = if (connected) null else it.observationError,
            )
        }
    }

    private suspend fun recoverObservation(failure: Exception): Boolean {
        if (failure is ClientException.AuthenticationRequired) {
            refresh()
            synchronization?.join()
            return state.value.connection != Connection.SIGNED_OUT
        }
        val error =
            when (failure) {
                is ClientException.PermissionDenied -> R.string.error_permission
                is ClientException.NotFound -> R.string.error_response
                is ClientException.InvalidResponse -> R.string.error_response
                is ClientException.Rejected -> R.string.error_response
                else -> null
            }
        if (error != null) stateFlow.update { it.copy(observationError = error) }
        return error == null
    }

    fun loadOlderMessages(rows: ULong) {
        val snapshot = state.value
        val goal = snapshot.goal ?: return
        val session = snapshot.session ?: return
        val current = client ?: return
        if (
            rows == 0uL ||
                snapshot.loadingHistory ||
                (snapshot.historyStarted && snapshot.historyCursor == null) ||
                (!snapshot.historyStarted && snapshot.historyBefore == null)
        )
            return
        accountScope.launch {
            stateFlow.update { it.copy(loadingHistory = true) }
            try {
                var cursor = snapshot.historyCursor
                val seen = mutableSetOf<String>()
                cursor?.let(seen::add)
                var page: dev.gesang.nativeclient.TranscriptPageView
                do {
                    page =
                        current.transcriptPage(
                            session.agentId,
                            goal.conversationId,
                            rows,
                            cursor,
                            if (snapshot.historyStarted) null else snapshot.historyBefore,
                        )
                    cursor = page.cursor
                    if (cursor != null && !seen.add(cursor))
                        error("The source history cursor did not advance.")
                } while (page.entries.isEmpty() && cursor != null)
                if (state.value.selectedGoalId == goal.goalId)
                    stateFlow.update { old ->
                        val existing = old.transcript.mapTo(mutableSetOf()) { it.entryId }
                        old.copy(
                            transcript =
                                (old.transcript + page.entries.filterNot { it.entryId in existing })
                                    .sortedBy { it.entryId },
                            historyCursor = cursor,
                            historyStarted = true,
                        )
                    }
                if (state.value.selectedGoalId == goal.goalId)
                    queueTranscriptCache(state.value, page.entries)
            } catch (failure: Exception) {
                report(failure)
            } finally {
                if (state.value.selectedGoalId == goal.goalId)
                    stateFlow.update { it.copy(loadingHistory = false) }
            }
        }
    }

    private fun queueTranscriptCache(snapshot: AppState, changed: List<TranscriptEntryView>) {
        // No-op in cloud-only zero-local-storage build.
    }

    fun loadLearning() {
        val current = client ?: return
        val session = state.value.session ?: return
        if (state.value.loadingLearning) return
        accountScope.launch {
            stateFlow.update { it.copy(loadingLearning = true, learningError = null) }
            try {
                val learning = current.learning(session.agentId)
                stateFlow.update { it.copy(learning = learning) }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { it.copy(learningError = R.string.error_unavailable) }
            } finally {
                stateFlow.update { it.copy(loadingLearning = false) }
            }
        }
    }

    fun learningAction(action: LearningAction) {
        val current = client ?: return
        val session = state.value.session ?: return
        if (state.value.learningBusy) return
        accountScope.launch {
            stateFlow.update { it.copy(learningBusy = true, learningError = null) }
            try {
                current.actOnLearning(session.agentId, action)
                loadLearning()
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { it.copy(learningError = R.string.learning_outcome_unknown) }
            } finally {
                stateFlow.update { it.copy(learningBusy = false) }
            }
        }
    }

    fun saveLearningSettings(change: LearningSettingsChange) {
        val current = client ?: return
        val session = state.value.session ?: return
        if (state.value.learningBusy) return
        accountScope.launch {
            stateFlow.update { it.copy(learningBusy = true, learningError = null) }
            try {
                current.updateLearningSettings(session.agentId, change)
                loadLearning()
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { it.copy(learningError = R.string.learning_outcome_unknown) }
            } finally {
                stateFlow.update { it.copy(learningBusy = false) }
            }
        }
    }

    fun refreshNotifications() {
        val saved = account?.takeIf { it.ownerId != null } ?: return
        accountScope.launch {
            try {
                val preference = withContext(Dispatchers.IO) { messaging.preference(saved) }
                when {
                    preference.revocationPending && !preference.enabled ->
                        stateFlow.update { it.copy(pushPhase = PushPhase.REVOCATION_PENDING) }
                    !preference.enabled -> stateFlow.update { it.copy(pushPhase = PushPhase.OFF) }
                    !messaging.systemPermissionGranted() ->
                        stateFlow.update { it.copy(pushPhase = PushPhase.PERMISSION_REQUIRED) }
                    else -> {
                        stateFlow.update {
                            it.copy(pushPhase = PushPhase.REGISTERING, pushError = null)
                        }
                        val (started, hasDistributor) =
                            withContext(Dispatchers.IO) {
                                val ok = messaging.registerUnifiedPush(force = false)
                                val distributorPresent =
                                    if (ok) true else messaging.hasUnifiedPushDistributor()
                                ok to distributorPresent
                            }
                        if (started) {
                            synchronizePush()
                        } else {
                            val error =
                                if (hasDistributor)
                                    R.string.notification_registration_failed
                                else R.string.notification_distributor_missing
                            stateFlow.update {
                                it.copy(
                                    pushPhase = PushPhase.SERVER_PENDING,
                                    pushError = error,
                                )
                            }
                        }
                    }
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update {
                    it.copy(
                        pushPhase = PushPhase.SERVER_PENDING,
                        pushError = R.string.notification_registration_failed,
                    )
                }
            }
        }
    }

    fun enableNotifications() {
        val saved = account?.takeIf { it.ownerId != null } ?: return
        if (signingOut) return
        accountScope.launch {
            try {
                if (!messaging.systemPermissionGranted()) {
                    stateFlow.update { it.copy(pushPhase = PushPhase.PERMISSION_REQUIRED) }
                    return@launch
                }
                withContext(Dispatchers.IO) {
                    val preference = messaging.preference(saved)
                    messaging.save(
                        saved,
                        preference.copy(revision = UUID.randomUUID().toString(), enabled = true),
                    )
                }
                stateFlow.update { it.copy(pushPhase = PushPhase.REGISTERING, pushError = null) }
                val started =
                    withContext(Dispatchers.IO) {
                        messaging.registerUnifiedPush(force = true)
                    }
                if (started) {
                    synchronizePush()
                } else {
                    stateFlow.update {
                        it.copy(
                            pushPhase = PushPhase.SERVER_PENDING,
                            pushError = R.string.notification_distributor_missing,
                        )
                    }
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update {
                    it.copy(
                        pushPhase = PushPhase.SERVER_PENDING,
                        pushError = R.string.notification_registration_failed,
                    )
                }
            }
        }
    }

    private fun synchronizePush() {
        if (signingOut || account?.ownerId == null) return
        pushDirty = true
        if (pushSynchronization?.isActive == true) return
        pushSynchronization = accountScope.launch {
            do {
                pushDirty = false
                val saved = account ?: return@launch
                val current = client ?: return@launch
                try {
                    val preference = withContext(Dispatchers.IO) { messaging.preference(saved) }
                    if (!preference.enabled || !messaging.systemPermissionGranted()) return@launch
                    when (messaging.provider()) {
                        PushProviderKind.UNIFIED_PUSH -> {
                            val (upState, hasDistributor) =
                                withContext(Dispatchers.IO) {
                                    val currentState = messaging.unifiedPushState()
                                    val distributorPresent =
                                        if (
                                            currentState.failedReason == null &&
                                                currentState.endpoint == null
                                        ) {
                                            messaging.hasUnifiedPushDistributor()
                                        } else {
                                            true
                                        }
                                    currentState to distributorPresent
                                }
                            val endpoint =
                                when (
                                    val decision =
                                        resolveUnifiedPushSync(
                                            state = upState,
                                            hasDistributor = hasDistributor,
                                            online = state.value.connection == Connection.ONLINE,
                                        )
                                ) {
                                    is UnifiedPushSyncDecision.Register -> decision.endpoint
                                    UnifiedPushSyncDecision.RegistrationFailed -> {
                                        stateFlow.update {
                                            it.copy(
                                                pushPhase = PushPhase.SERVER_PENDING,
                                                pushError = R.string.notification_registration_failed,
                                            )
                                        }
                                        return@launch
                                    }
                                    UnifiedPushSyncDecision.DistributorMissing -> {
                                        stateFlow.update {
                                            it.copy(
                                                pushPhase = PushPhase.SERVER_PENDING,
                                                pushError = R.string.notification_distributor_missing,
                                            )
                                        }
                                        return@launch
                                    }
                                    UnifiedPushSyncDecision.Waiting -> {
                                        stateFlow.update {
                                            it.copy(
                                                pushPhase = PushPhase.SERVER_PENDING,
                                                pushError = null,
                                            )
                                        }
                                        return@launch
                                    }
                                }
                            stateFlow.update {
                                it.copy(pushPhase = PushPhase.SERVER_PENDING, pushError = null)
                            }
                            current.registerUnifiedPush(preference.deviceId, endpoint)
                            val applied =
                                withContext(Dispatchers.IO) {
                                    val latest = messaging.preference(saved)
                                    if (
                                        latest.revision == preference.revision &&
                                            latest.enabled &&
                                            messaging.unifiedPushEndpoint() == endpoint
                                    ) {
                                        messaging.save(
                                            saved,
                                            latest.copy(
                                                registeredEndpoint = endpoint,
                                                revocationPending = false,
                                            ),
                                        )
                                        messaging.recordUnifiedPushRegistered(endpoint)
                                        true
                                    } else false
                                }
                            if (applied) {
                                stateFlow.update { it.copy(pushPhase = PushPhase.REGISTERED) }
                            }
                        }
                    }
                } catch (failure: Exception) {
                    if (failure is CancellationException) throw failure
                    stateFlow.update {
                        it.copy(
                            pushPhase = PushPhase.SERVER_PENDING,
                            pushError = R.string.notification_registration_failed,
                        )
                    }
                }
            } while (pushDirty)
        }
    }

    fun disableNotifications() {
        val saved = account ?: return
        val current = client ?: return
        if (signingOut) return
        accountScope.launch {
            try {
                val preference = withContext(Dispatchers.IO) { messaging.disableLocal(saved) }
                stateFlow.update {
                    it.copy(pushPhase = PushPhase.REVOCATION_PENDING, pushError = null)
                }
                withContext(Dispatchers.IO) { messaging.stopProvider() }
                val revoked =
                    withTimeoutOrNull(5_000L) {
                        current.revokeDevicePush(preference.deviceId)
                        true
                    } == true
                if (revoked) {
                    withContext(Dispatchers.IO) {
                        messaging.save(
                            saved,
                            preference.copy(
                                revocationPending = false,
                                registeredInstallationId = null,
                                registeredEndpoint = null,
                            ),
                        )
                    }
                    stateFlow.update { it.copy(pushPhase = PushPhase.OFF) }
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update {
                    it.copy(
                        pushPhase = PushPhase.REVOCATION_PENDING,
                        pushError = R.string.notification_revocation_pending,
                    )
                }
            }
        }
    }

    fun openNotification(agentId: String, goalId: String) {
        notificationDestination = NotificationDestination(agentId, goalId)
        refresh()
    }

    private fun openNotificationDestination(session: SessionView) {
        val destination = notificationDestination ?: return
        notificationDestination = null
        if (destination.agentId == session.agentId) selectGoal(destination.goalId)
        else stateFlow.update { it.copy(error = R.string.error_notification_account) }
    }

    fun editDraft(text: String) {
        if (state.value.loadingDraft) return
        stateFlow.update { it.copy(draft = text, draftRevision = UUID.randomUUID().toString()) }
    }

    fun selectPermission(permission: Permission) {
        val current = client ?: return
        val session = state.value.session ?: return
        if (state.value.busy) return
        accountScope.launch {
            stateFlow.update { it.copy(busy = true, error = null) }
            try {
                val grant = current.selectPermission(session.agentId, permission, emptyList())
                stateFlow.update { it.copy(session = session.copy(grant = grant)) }
            } catch (failure: Exception) {
                report(failure)
            } finally {
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    fun send() {
        val snapshot = state.value
        val current = client ?: return
        val session = snapshot.session ?: return
        if (
            snapshot.connection != Connection.ONLINE ||
                snapshot.busy ||
                activeCommand != null ||
                snapshot.loadingDraft ||
                snapshot.draft.isBlank()
        )
            return
        accountScope.launch {
            stateFlow.update { it.copy(busy = true, error = null) }
            try {
                val goal = snapshot.goal
                if (goal?.phase == GoalPhase.FAILED) {
                    stateFlow.update { it.copy(error = R.string.terminal_new_conversation) }
                    return@launch
                }
                val command =
                    if (goal == null) {
                        val grant = session.grant ?: return@launch
                        current.prepareGoalWithModel(
                            session.agentId,
                            grant,
                            snapshot.draft,
                            emptyList(),
                            snapshot.selectedModel,
                        )
                    } else if (
                        goal.phase == GoalPhase.COMPLETED || goal.phase == GoalPhase.STOPPED
                    ) {
                        val grant = session.grant ?: return@launch
                        current.prepareContinuation(
                            session.agentId,
                            grant,
                            goal.goalId,
                            goal.version,
                            snapshot.draft,
                            emptyList(),
                        )
                    } else
                        current.prepareInput(
                            session.agentId,
                            goal.goalId,
                            goal.version,
                            snapshot.draft,
                            goal.questionId,
                        )
                persistBeforeDelivery(command, snapshot)
                val receipt = current.submit(command)
                applyReceipt(receipt)
            } catch (failure: Exception) {
                report(failure)
            } finally {
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    private suspend fun persistBeforeDelivery(
        command: PendingCommand,
        draft: AppState? = null,
        sourceGoalId: String? = draft?.selectedGoalId,
    ) {
        activeCommand = command
        activeCommandText = draft?.draft
        activeCommandDraftRevision = draft?.draftRevision
        activeCommandGoalId = sourceGoalId
        stateFlow.update {
            it.copy(hasPending = true, pendingText = activeCommandText, pendingRejected = false)
        }
    }

    private suspend fun reconcilePending() {
        val command = activeCommand ?: return
        val current = client ?: return
        val receipt =
            try {
                current.requestStatus(command.requestId())
            } catch (_: ClientException.NotFound) {
                current.submit(command)
            }
        applyReceipt(receipt)
    }

    private suspend fun applyReceipt(receipt: dev.gesang.nativeclient.ReceiptView) {
        val pending = activeCommand ?: throw ClientException.InvalidResponse()
        if (receipt.requestId != pending.requestId() || receipt.agentId != pending.agentId()) {
            throw ClientException.InvalidResponse()
        }
        if (receipt.state == ReceiptState.PENDING) return
        val current = client ?: return
        val session = state.value.session ?: return
        if (receipt.state == ReceiptState.REJECTED) {
            stateFlow.update { it.copy(error = R.string.receipt_rejected, pendingRejected = true) }
            return
        } else {
            val goalId = receipt.goalId
            if (goalId != null) {
                val goal = current.goal(session.agentId, goalId)
                val origRev = activeCommandDraftRevision
                val origGoalId = activeCommandGoalId
                stateFlow.update { old ->
                    val clearDraft =
                        origRev != null &&
                            origRev == old.draftRevision &&
                            origGoalId == old.selectedGoalId
                    old.copy(
                        goals = old.goals.filterNot { it.goalId == goalId } + goal,
                        selectedGoalId =
                            if (old.selectedGoalId == origGoalId) goalId
                            else old.selectedGoalId,
                        draft = if (clearDraft) "" else old.draft,
                        draftRevision =
                            if (clearDraft) UUID.randomUUID().toString() else old.draftRevision,
                    )
                }
                if (state.value.selectedGoalId == goalId) startObserving(goal, session)
            }
        }
        activeCommand = null
        activeCommandText = null
        activeCommandDraftRevision = null
        activeCommandGoalId = null
        stateFlow.update {
            it.copy(hasPending = false, pendingText = null, pendingRejected = false)
        }
    }

    fun stopGoal() {
        val snapshot = state.value
        val current = client ?: return
        val session = snapshot.session ?: return
        val goal = snapshot.goal ?: return
        if (snapshot.busy || activeCommand != null) return
        accountScope.launch {
            stateFlow.update { it.copy(busy = true, error = null) }
            try {
                val command = current.prepareStop(session.agentId, goal.goalId, goal.version)
                persistBeforeDelivery(command, sourceGoalId = goal.goalId)
                applyReceipt(current.submit(command))
            } catch (failure: Exception) {
                report(failure)
            } finally {
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    fun resumeGoal(text: String) {
        val current = client ?: return
        val snapshot = state.value
        val session = snapshot.session ?: return
        val grant = session.grant ?: return
        val goal = snapshot.goal ?: return
        if (
            snapshot.busy ||
                activeCommand != null ||
                snapshot.connection != Connection.ONLINE ||
                goal.phase != GoalPhase.WAITING_AUTHORIZATION
        )
            return
        accountScope.launch {
            stateFlow.update { it.copy(busy = true, error = null) }
            try {
                val latest = current.goal(session.agentId, goal.goalId)
                if (latest.phase != GoalPhase.WAITING_AUTHORIZATION)
                    throw ClientException.Conflict()
                val command =
                    current.prepareResume(
                        session.agentId,
                        grant,
                        latest.goalId,
                        latest.version,
                        text,
                        latest.questionId,
                    )
                persistBeforeDelivery(command, sourceGoalId = goal.goalId)
                applyReceipt(current.submit(command))
            } catch (failure: Exception) {
                report(failure)
            } finally {
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    fun revoke() {
        if (state.value.busy || signingOut) return
        val session = state.value.session ?: return
        val grant = session.grant ?: return
        val current = client ?: return
        accountScope.launch {
            stateFlow.update { it.copy(busy = true, error = null) }
            try {
                current.revokeGrant(session.agentId, grant.id)
                stateFlow.update { it.copy(session = session.copy(grant = null)) }
            } catch (failure: Exception) {
                report(failure)
            } finally {
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    fun loadModelSettings() {
        val current = client ?: return
        val session = state.value.session ?: return
        if (state.value.loadingModels) return
        accountScope.launch {
            stateFlow.update {
                it.copy(loadingModels = true, modelsError = null, modelsSaved = false)
            }
            try {
                val catalog = current.modelCatalog(session.agentId)
                val settings = current.modelSettingsView(session.agentId)
                stateFlow.update { currentState ->
                    currentState.copy(
                        modelCatalog = catalog,
                        modelSettings = settings,
                        selectedModel =
                            currentState.selectedModel ?: catalog.current ?: settings.execution,
                    )
                }
            } catch (failure: Exception) {
                stateFlow.update { it.copy(modelsError = errorString(failure)) }
            } finally {
                stateFlow.update { it.copy(loadingModels = false) }
            }
        }
    }

    fun selectModel(selection: ModelSelectionView?) {
        stateFlow.update { it.copy(selectedModel = selection, modelsSaved = false) }
    }

    fun saveModelApiKey(provider: String, apiKey: String) {
        val current = client ?: return
        val session = state.value.session ?: return
        if (state.value.modelsBusy || provider.isBlank() || apiKey.isBlank()) return
        accountScope.launch {
            stateFlow.update {
                it.copy(modelsBusy = true, modelsError = null, modelsSaved = false)
            }
            try {
                current.setModelApiKey(session.agentId, provider, apiKey)
                val settings = current.modelSettingsView(session.agentId)
                stateFlow.update { it.copy(modelSettings = settings, modelsSaved = true) }
            } catch (failure: Exception) {
                stateFlow.update { it.copy(modelsError = errorString(failure)) }
            } finally {
                stateFlow.update { it.copy(modelsBusy = false) }
            }
        }
    }

    fun removeModelApiKey(provider: String) {
        val current = client ?: return
        val session = state.value.session ?: return
        if (state.value.modelsBusy || provider.isBlank()) return
        accountScope.launch {
            stateFlow.update {
                it.copy(modelsBusy = true, modelsError = null, modelsSaved = false)
            }
            try {
                current.removeModelApiKey(session.agentId, provider)
                val settings = current.modelSettingsView(session.agentId)
                stateFlow.update { it.copy(modelSettings = settings, modelsSaved = true) }
            } catch (failure: Exception) {
                stateFlow.update { it.copy(modelsError = errorString(failure)) }
            } finally {
                stateFlow.update { it.copy(modelsBusy = false) }
            }
        }
    }

    private fun errorString(failure: Exception): Int =
        when (failure) {
            is ClientException.AuthenticationRequired -> R.string.error_authentication
            is ClientException.PermissionDenied -> R.string.error_permission
            is ClientException.ConnectionUnavailable -> R.string.error_connection
            is ClientException.InvalidResponse -> R.string.error_response
            else -> R.string.error_unavailable
        }

    fun selectImprovementGrant(permission: Permission = Permission.FULL_ACCESS) {
        val current = client ?: return
        val session = state.value.session ?: return
        if (state.value.learningBusy || signingOut) return
        accountScope.launch {
            stateFlow.update { it.copy(learningBusy = true, learningError = null) }
            try {
                val grant =
                    current.selectImprovementGrant(session.agentId, permission, emptyList())
                stateFlow.update { it.copy(session = session.copy(improvementGrant = grant)) }
            } catch (failure: Exception) {
                report(failure)
            } finally {
                stateFlow.update { it.copy(learningBusy = false) }
            }
        }
    }

    fun revokeImprovementGrant() {
        val current = client ?: return
        val session = state.value.session ?: return
        val grant = session.improvementGrant ?: return
        if (state.value.learningBusy || signingOut) return
        accountScope.launch {
            stateFlow.update { it.copy(learningBusy = true, learningError = null) }
            try {
                current.revokeImprovementGrant(session.agentId, grant.id)
                stateFlow.update { it.copy(session = session.copy(improvementGrant = null)) }
            } catch (failure: Exception) {
                report(failure)
            } finally {
                stateFlow.update { it.copy(learningBusy = false) }
            }
        }
    }

    fun signOut() {
        if (signingOut) return
        signingOut = true
        stateFlow.update { it.copy(busy = true) }
        queueTranscriptCache(state.value, state.value.transcript)
        val departing = account
        val departingClient = client
        client = null
        stopHubObservation()
        synchronization?.cancel()
        viewModelScope.launch {
            try {
                val push =
                    if (departing?.ownerId != null)
                        withContext(Dispatchers.IO) { messaging.disableLocal(departing) }
                    else null
                bootstrap?.cancelAndJoin()
                authorizationJob?.cancelAndJoin()
                accountJob.cancelAndJoin()
                withContext(Dispatchers.IO) {
                    store.clear("account")
                    store.clear("authorization")
                }
                account = null
                attempt = null
                attemptEndpoint = null
                var revocationPending = push?.revocationPending == true
                if (
                    push?.revocationPending == true && departingClient != null && departing != null
                ) {
                    try {
                        if (
                            withTimeoutOrNull(5_000L) {
                                departingClient.revokeDevicePush(push.deviceId)
                                true
                            } == true
                        ) {
                            withContext(Dispatchers.IO) {
                                messaging.save(
                                    departing,
                                    push.copy(
                                        revocationPending = false,
                                        registeredInstallationId = null,
                                        registeredEndpoint = null,
                                    ),
                                )
                            }
                            revocationPending = false
                        }
                    } catch (failure: Exception) {
                        if (failure is CancellationException) throw failure
                        // Keep the server revocation visibly pending; never retain credentials for
                        // it.
                    }
                }
                withContext(Dispatchers.IO) { messaging.stopProvider() }
                client = null
                activeCommand = null
                activeCommandText = null
                activeCommandDraftRevision = null
                activeCommandGoalId = null
                stateFlow.value =
                    AppState(
                        endpoint = state.value.endpoint,
                        error =
                            if (revocationPending) R.string.notification_revocation_pending
                            else null,
                    )
            } catch (failure: Exception) {
                report(failure, R.string.error_storage)
            } finally {
                signingOut = false
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    fun editRejectedDelivery() {
        val text = activeCommandText ?: return
        if (!state.value.pendingRejected || state.value.loadingDraft)
            return
        accountScope.launch {
            stateFlow.update { it.copy(busy = true) }
            try {
                editDraft(text)
                activeCommand = null
                activeCommandText = null
                activeCommandDraftRevision = null
                activeCommandGoalId = null
                stateFlow.update {
                    it.copy(
                        hasPending = false,
                        pendingRejected = false,
                        pendingText = null,
                        error = null,
                    )
                }
            } catch (failure: Exception) {
                report(failure, R.string.error_storage)
            } finally {
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    fun discardRejectedDelivery() {
        if (!state.value.pendingRejected || state.value.busy) return
        accountScope.launch {
            stateFlow.update { it.copy(busy = true) }
            try {
                clearActiveCommand()
                stateFlow.update {
                    it.copy(
                        hasPending = false,
                        pendingRejected = false,
                        pendingText = null,
                        error = null,
                    )
                }
            } catch (failure: Exception) {
                report(failure, R.string.error_storage)
            } finally {
                stateFlow.update { it.copy(busy = false) }
            }
        }
    }

    fun setThemeMode(mode: ThemeMode) {
        uiPrefs.edit().putString(THEME_MODE_KEY, mode.name).apply()
        stateFlow.update { it.copy(themeMode = mode) }
    }

    fun selectTab(tab: HubTab) {
        stateFlow.update { it.copy(selectedTab = tab) }
        if (tab == HubTab.MEMORY) {
            refreshMemoryHub()
        }
    }

    fun selectMemorySegment(segment: MemorySegment) {
        stateFlow.update { it.copy(memorySegment = segment) }
    }

    fun selectMemoryCategory(category: MemoryCategoryView?) {
        stateFlow.update { it.copy(memoryCategoryFilter = category) }
        refreshMemoryHub()
    }

    fun updateMemorySearchQuery(query: String) {
        stateFlow.update { it.copy(memorySearchQuery = query) }
        memorySearchJob?.cancel()
        val trimmed = query.trim()
        if (trimmed.isEmpty()) {
            stateFlow.update { it.copy(memorySearchHits = null) }
            return
        }
        val current = client ?: return
        memorySearchJob =
            accountScope.launch {
                delay(220L)
                stateFlow.update { it.copy(loadingMemories = true) }
                try {
                    val hits = current.searchMemories(trimmed, 20u)
                    if (stateFlow.value.memorySearchQuery.trim() == trimmed) {
                        stateFlow.update { it.copy(memorySearchHits = hits) }
                    }
                } catch (failure: Exception) {
                    if (failure is CancellationException) throw failure
                } finally {
                    stateFlow.update { it.copy(loadingMemories = false) }
                }
            }
    }

    fun refreshMemoryHub() {
        val current = client ?: return
        if (signingOut) return
        val category = stateFlow.value.memoryCategoryFilter
        accountScope.launch {
            stateFlow.update { it.copy(loadingMemories = true, loadingLineage = true) }
            try {
                coroutineScope {
                    val memsJob = async {
                        current.listMemories(MemoryStatusView.APPROVED, category)
                    }
                    val lineageJob = async { current.listLineageDocs() }
                    val mems = memsJob.await()
                    val docs = lineageJob.await()
                    stateFlow.update {
                        it.copy(
                            memories = mems,
                            lineageDocs = docs,
                            loadingMemories = false,
                            loadingLineage = false,
                        )
                    }
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { it.copy(loadingMemories = false, loadingLineage = false) }
            }
        }
    }

    fun revokeMemory(memoryId: String, stepUpReceipt: String? = null) {
        val current = client ?: return
        if (memoryId in stateFlow.value.revokingMemoryIds) return
        stateFlow.update { it.copy(revokingMemoryIds = it.revokingMemoryIds + memoryId) }
        accountScope.launch {
            try {
                current.revokeMemory(memoryId, stepUpReceipt = stepUpReceipt)
                stateFlow.update { old ->
                    old.copy(
                        memories = old.memories.filterNot { it.memoryId == memoryId },
                        memorySearchHits =
                            old.memorySearchHits?.filterNot { it.memory.memoryId == memoryId },
                        revokingMemoryIds = old.revokingMemoryIds - memoryId,
                    )
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { it.copy(revokingMemoryIds = it.revokingMemoryIds - memoryId) }
            }
        }
    }

    fun triggerMemoryDistill() {
        val current = client ?: return
        if (stateFlow.value.distillingMemories) return
        stateFlow.update { it.copy(distillingMemories = true, lastDistillSummary = null) }
        accountScope.launch {
            try {
                val summary = current.triggerMemoryDistill(10u)
                stateFlow.update {
                    it.copy(
                        distillingMemories = false,
                        lastDistillSummary = summary,
                    )
                }
                if (summary.candidatesProposed > 0uL) {
                    refreshHub()
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update {
                    it.copy(
                        distillingMemories = false,
                        lastDistillSummary = null,
                        error = R.string.error_unavailable,
                    )
                }
            }
        }
    }

    fun selectTagFilter(tag: String?) {
        stateFlow.update { it.copy(selectedTagFilter = tag) }
    }

    fun toggleOnlineNodesOnly() {
        stateFlow.update { it.copy(onlineNodesOnly = !it.onlineNodesOnly) }
    }

    fun openHubNotification(
        kind: String,
        nodeId: String,
        decisionId: String?,
        sessionId: String?,
    ) {
        if (kind == "decision_required") {
            stateFlow.update {
                it.copy(
                    selectedTab = HubTab.INBOX,
                    focusedDecisionId = decisionId,
                    selectedRemoteSession = null,
                )
            }
            refreshHub()
        } else if (sessionId != null) {
            stateFlow.update {
                it.copy(selectedTab = HubTab.FLEET, focusedDecisionId = null)
            }
            openRemoteSession(nodeId, sessionId)
        } else {
            stateFlow.update { it.copy(selectedTab = HubTab.FLEET, focusedDecisionId = null) }
            refreshHub()
        }
    }

    fun refreshHub() {
        val current = client ?: return
        if (signingOut) return
        refreshUiBootstrap()
        accountScope.launch {
            try {
                val (nodes, sessions, decisions) =
                    fetchHubSnapshot(current)
                stateFlow.update { old ->
                    val pendingIds = decisions.mapTo(HashSet()) { it.decisionId }
                    old.copy(
                        nodes = nodes,
                        remoteSessions = sessions,
                        decisions = decisions,
                        resolvingDecisions =
                            old.resolvingDecisions.filterKeys { it in pendingIds },
                        decisionErrors = old.decisionErrors.filterKeys { it in pendingIds },
                    )
                }
            } catch (failure: ClientException.AuthenticationRequired) {
                try {
                    refreshCredentials()
                    val renewed = client ?: return@launch
                    val (nodes, sessions, decisions) = fetchHubSnapshot(renewed)
                    stateFlow.update { old ->
                        old.copy(nodes = nodes, remoteSessions = sessions, decisions = decisions)
                    }
                } catch (inner: Exception) {
                    if (inner is CancellationException) throw inner
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
            }
        }
        refreshMemoryHub()
    }

    private suspend fun fetchHubSnapshot(
        activeClient: Client
    ): Triple<List<NodeView>, List<RemoteSessionView>, List<DecisionCardView>> = coroutineScope {
        val nodesDeferred = async { activeClient.listNodes() }
        val sessionsDeferred = async { activeClient.listRemoteSessions(null, null, null) }
        val decisionsDeferred = async {
            activeClient.listDecisions(DecisionStatusView.PENDING, null)
        }
        Triple(nodesDeferred.await(), sessionsDeferred.await(), decisionsDeferred.await())
    }

    private fun startHubObservation() {
        if (!foreground || signingOut || client == null) return
        if (hubObservationJob?.isActive == true) return
        hubObservationJob = accountScope.launch {
            var backoffMs = 1_000L
            while (isActive && foreground && !signingOut) {
                val activeClient = client ?: break
                stateFlow.update { it.copy(hubObservation = ObservationConnection.CONNECTING) }
                var stream: HubObservation? = null
                try {
                    stream = activeClient.observeHub(stateFlow.value.hubLastEventId)
                    activeHubStream = stream
                    stateFlow.update { it.copy(hubObservation = ObservationConnection.LIVE) }
                    backoffMs = 1_000L
                    while (isActive && foreground && !signingOut) {
                        val event = stream.next()
                        stateFlow.update { old ->
                            old.copy(
                                hubLastEventId =
                                    if (event.kind == HubEventKindView.RESET) null
                                    else event.id ?: old.hubLastEventId
                            )
                        }
                        when (event.kind) {
                            HubEventKindView.UI_CONFIG_UPDATED -> {
                                refreshUiBootstrap()
                            }
                            HubEventKindView.MCP_CATALOG_UPDATED,
                            HubEventKindView.UI_RELOAD_AVAILABLE -> {}
                            HubEventKindView.RESET,
                            HubEventKindView.NODE_UPDATED,
                            HubEventKindView.SESSION_UPDATED,
                            HubEventKindView.DECISION_CREATED,
                            HubEventKindView.DECISION_UPDATED,
                            HubEventKindView.COMMAND_UPDATED -> {
                                refreshHub()
                            }
                        }
                    }
                } catch (failure: CancellationException) {
                    throw failure
                } catch (failure: ClientException.AuthenticationRequired) {
                    try {
                        refreshCredentials()
                    } catch (_: Exception) {
                        stateFlow.update {
                            it.copy(hubObservation = ObservationConnection.OFFLINE)
                        }
                        break
                    }
                } catch (_: Exception) {
                    stateFlow.update { it.copy(hubObservation = ObservationConnection.OFFLINE) }
                } finally {
                    stream?.disconnect()
                    if (activeHubStream === stream) activeHubStream = null
                }
                if (!foreground || signingOut) break
                delay(backoffMs)
                backoffMs = (backoffMs * 2L).coerceAtMost(15_000L)
            }
        }
    }

    private fun stopHubObservation() {
        activeHubStream?.disconnect()
        activeHubStream = null
        hubObservationJob?.cancel()
        hubObservationJob = null
    }

    fun resolveDecision(
        decisionId: String,
        optionId: String?,
        freeText: String? = null,
        approved: Boolean? = null,
        reason: String? = null,
        stepUpReceipt: String? = null,
    ) {
        val current = client ?: return
        val card = stateFlow.value.decisions.firstOrNull { it.decisionId == decisionId } ?: return
        if (decisionId in stateFlow.value.resolvingDecisions) return
        val requestId = UUID.randomUUID().toString()
        stateFlow.update { old ->
            old.copy(
                resolvingDecisions = old.resolvingDecisions + (decisionId to card.nodeName),
                decisionErrors = old.decisionErrors - decisionId,
            )
        }
        accountScope.launch {
            try {
                when (
                    val outcome =
                        current.resolveDecision(
                            decisionId = decisionId,
                            requestId = requestId,
                            optionId = optionId,
                            freeText = freeText?.takeIf { it.isNotBlank() },
                            approved = approved,
                            reason = reason,
                            stepUpReceipt = stepUpReceipt,
                        )
                ) {
                    is DecisionResolveOutcome.Settled -> {
                        stateFlow.update { old ->
                            old.copy(
                                decisions = old.decisions.filterNot { it.decisionId == decisionId },
                                resolvingDecisions = old.resolvingDecisions - decisionId,
                                focusedDecisionId =
                                    if (old.focusedDecisionId == decisionId) null
                                    else old.focusedDecisionId,
                            )
                        }
                    }
                    is DecisionResolveOutcome.Dispatched -> {
                        // Keep calm confirming state until SSE DecisionUpdated arrives;
                        // if still unresolved after 8s and a refresh, clear spinner with retry hint.
                        delay(8_000L)
                        if (decisionId in stateFlow.value.resolvingDecisions) {
                            try {
                                val (nodes, sessions, decisions) = fetchHubSnapshot(current)
                                stateFlow.update { old ->
                                    val stillPending =
                                        decisions.any { it.decisionId == decisionId }
                                    old.copy(
                                        nodes = nodes,
                                        remoteSessions = sessions,
                                        decisions = decisions,
                                        resolvingDecisions = old.resolvingDecisions - decisionId,
                                        decisionErrors =
                                            if (stillPending) {
                                                old.decisionErrors +
                                                    (decisionId to
                                                        R.string.decision_dispatched_pending)
                                            } else {
                                                old.decisionErrors - decisionId
                                            },
                                    )
                                }
                            } catch (inner: Exception) {
                                if (inner is CancellationException) throw inner
                                stateFlow.update { old ->
                                    old.copy(
                                        resolvingDecisions = old.resolvingDecisions - decisionId,
                                        decisionErrors =
                                            old.decisionErrors +
                                                (decisionId to
                                                    R.string.decision_dispatched_pending),
                                    )
                                }
                            }
                        }
                    }
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                val errorRes =
                    when (failure) {
                        is ClientException.AuthenticationRequired -> R.string.error_authentication
                        is ClientException.PermissionDenied -> R.string.error_permission
                        is ClientException.ConnectionUnavailable -> R.string.error_connection
                        else -> R.string.error_unavailable
                    }
                stateFlow.update { old ->
                    old.copy(
                        resolvingDecisions = old.resolvingDecisions - decisionId,
                        decisionErrors = old.decisionErrors + (decisionId to errorRes),
                    )
                }
            }
        }
    }

    fun openRemoteSession(nodeId: String, sessionId: String) {
        stateFlow.update {
            it.copy(
                selectedRemoteSession = RemoteSessionKey(nodeId, sessionId),
                remoteMessages = emptyList(),
                remoteDraft = "",
                remoteSessionError = null,
            )
        }
        refreshRemoteMessages()
    }

    fun closeRemoteSession() {
        stateFlow.update {
            it.copy(
                selectedRemoteSession = null,
                remoteMessages = emptyList(),
                remoteDraft = "",
                remoteSessionError = null,
            )
        }
    }

    fun refreshRemoteMessages() {
        val current = client ?: return
        val key = stateFlow.value.selectedRemoteSession ?: return
        stateFlow.update { it.copy(loadingRemoteMessages = true, remoteSessionError = null) }
        accountScope.launch {
            try {
                val messages = current.fetchRemoteMessages(key.nodeId, key.sessionId, 40uL)
                stateFlow.update { old ->
                    if (old.selectedRemoteSession == key) {
                        old.copy(remoteMessages = messages, loadingRemoteMessages = false)
                    } else old
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { old ->
                    if (old.selectedRemoteSession == key) {
                        old.copy(
                            loadingRemoteMessages = false,
                            remoteSessionError = R.string.error_connection,
                        )
                    } else old
                }
            }
        }
    }

    fun editRemoteDraft(text: String) {
        stateFlow.update { it.copy(remoteDraft = text) }
    }

    fun sendRemoteMessage() {
        val current = client ?: return
        val key = stateFlow.value.selectedRemoteSession ?: return
        val text = stateFlow.value.remoteDraft.trim()
        if (text.isEmpty() || stateFlow.value.sendingRemoteMessage) return
        val requestId = UUID.randomUUID().toString()
        stateFlow.update { it.copy(sendingRemoteMessage = true, remoteSessionError = null) }
        accountScope.launch {
            try {
                current.sendRemoteMessage(key.nodeId, key.sessionId, requestId, text)
                stateFlow.update { old ->
                    if (old.selectedRemoteSession == key) {
                        old.copy(remoteDraft = "", sendingRemoteMessage = false)
                    } else old.copy(sendingRemoteMessage = false)
                }
                delay(400L)
                refreshRemoteMessages()
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update {
                    it.copy(
                        sendingRemoteMessage = false,
                        remoteSessionError = R.string.error_unavailable,
                    )
                }
            }
        }
    }

    fun spawnRemoteSession(
        nodeId: String,
        adapter: SessionAdapterView,
        workspace: String,
        prompt: String,
        title: String?,
        onSuccess: () -> Unit,
    ) {
        val current = client ?: return
        if (stateFlow.value.spawningSession) return
        val requestId = UUID.randomUUID().toString()
        stateFlow.update { it.copy(spawningSession = true, spawnError = null) }
        accountScope.launch {
            try {
                current.spawnRemoteSession(
                    nodeId = nodeId,
                    requestId = requestId,
                    adapter = adapter,
                    workspace = workspace.trim(),
                    prompt = prompt.trim(),
                    title = title?.trim()?.takeIf { it.isNotEmpty() },
                )
                stateFlow.update { it.copy(spawningSession = false, spawnError = null) }
                refreshHub()
                onSuccess()
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update {
                    it.copy(spawningSession = false, spawnError = R.string.error_unavailable)
                }
            }
        }
    }

    fun clearSpawnError() {
        stateFlow.update { it.copy(spawnError = null) }
    }

    fun revokeNode(nodeId: String, stepUpReceipt: String? = null) {
        val current = client ?: return
        if (stateFlow.value.revokingNodeId != null) return
        stateFlow.update { it.copy(revokingNodeId = nodeId) }
        accountScope.launch {
            try {
                current.revokeNode(nodeId, stepUpReceipt = stepUpReceipt)
                stateFlow.update { old ->
                    old.copy(
                        revokingNodeId = null,
                        nodes = old.nodes.filterNot { it.nodeId == nodeId },
                        remoteSessions = old.remoteSessions.filterNot { it.nodeId == nodeId },
                        decisions = old.decisions.filterNot { it.nodeId == nodeId },
                    )
                }
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { it.copy(revokingNodeId = null, error = R.string.error_unavailable) }
            }
        }
    }

    internal fun checkAppUpdate() {
        val activeClient = client ?: return
        viewModelScope.launch {
            try {
                val version = withContext(Dispatchers.IO) { activeClient.checkHubVersion() }
                val latestCode = version.androidLatestVersionCode?.toInt()
                val downloadPath = version.androidApkDownloadPath
                val sha256 = version.androidApkSha256
                val artifactName = downloadPath?.substringAfterLast('/')?.takeIf { it.isNotBlank() }
                if (
                    latestCode != null &&
                        latestCode > BuildConfig.VERSION_CODE &&
                        artifactName != null &&
                        !sha256.isNullOrBlank()
                ) {
                    stateFlow.update {
                        it.copy(
                            otaAvailableVersionName =
                                version.androidLatestVersionName ?: latestCode.toString(),
                            otaArtifactName = artifactName,
                            otaArtifactSha256 = sha256,
                            otaMessageRes = null,
                        )
                    }
                } else {
                    stateFlow.update {
                        it.copy(
                            otaAvailableVersionName = null,
                            otaArtifactName = null,
                            otaArtifactSha256 = null,
                        )
                    }
                }
            } catch (_: Exception) {
                // Non-fatal: older hubs may not expose /v1/version yet.
            }
        }
    }

    internal fun refreshUiBootstrap() {
        val activeClient = client ?: return
        if (signingOut) return
        accountScope.launch {
            try {
                val resp =
                    withContext(Dispatchers.IO) {
                        activeClient.fetchUiBootstrap(stateFlow.value.uiBootstrapEtag)
                    }
                if (resp.statusCode == 200u.toUShort() && resp.bodyJson.isNotBlank()) {
                    stateFlow.update {
                        it.copy(
                            uiBootstrapJson = resp.bodyJson,
                            uiBootstrapEtag = resp.etag,
                        )
                    }
                }
            } catch (_: Exception) {
                // Non-fatal: older hubs may not expose /v1/ui/bootstrap.
            }
        }
    }

    internal fun executeSduiAction(
        context: android.content.Context,
        method: String,
        path: String,
        bodyJson: String?,
    ) {
        val activeClient = client ?: return
        accountScope.launch {
            try {
                val resp =
                    withContext(Dispatchers.IO) {
                        activeClient.callHubJson(method, path, bodyJson, null)
                    }
                if (resp.statusCode == 428u.toUShort()) {
                    val scope =
                        runCatching {
                                org.json.JSONObject(resp.bodyJson)
                                    .optString("actionScope", "security_settings")
                            }
                            .getOrDefault("security_settings")
                    promptStepUp(context, scope) { receipt ->
                        accountScope.launch {
                            withContext(Dispatchers.IO) {
                                activeClient.callHubJson(method, path, bodyJson, receipt)
                            }
                            refreshHub()
                        }
                    }
                    return@launch
                }
                refreshHub()
            } catch (_: Exception) {
                // Ignore transient SDUI action error; refresh restores current state.
            }
        }
    }

    internal fun performAppUpdate(context: android.content.Context) {
        val activeClient = client ?: return
        val current = stateFlow.value
        val artifactName = current.otaArtifactName ?: return
        val expectedSha = current.otaArtifactSha256 ?: return
        if (current.otaDownloading) return
        if (!dev.gesang.app.platform.ApkUpdater.canRequestPackageInstalls(context)) {
            stateFlow.update {
                it.copy(otaMessageRes = R.string.ota_update_install_permission)
            }
            dev.gesang.app.platform.ApkUpdater.openInstallPermissionSettings(context)
            return
        }
        stateFlow.update {
            it.copy(otaDownloading = true, otaMessageRes = R.string.ota_update_downloading)
        }
        viewModelScope.launch {
            try {
                val dest = dev.gesang.app.platform.ApkUpdater.otaApkFile(context)
                withContext(Dispatchers.IO) {
                    activeClient.downloadReleaseArtifactIncremental(
                        artifactName = artifactName,
                        expectedSha256 = expectedSha,
                        baseFilePath = dev.gesang.app.platform.ApkUpdater.currentBaseApkPath(context),
                        destPath = dest.absolutePath,
                    )
                }
                stateFlow.update { it.copy(otaDownloading = false, otaMessageRes = null) }
                dev.gesang.app.platform.ApkUpdater.launchInstaller(context, dest)
            } catch (_: Exception) {
                stateFlow.update {
                    it.copy(otaDownloading = false, otaMessageRes = R.string.ota_update_failed)
                }
            }
        }
    }

    fun signInWithPassword(password: String) {
        val endpoint = stateFlow.value.endpoint.trim().trimEnd('/')
        if (endpoint.isEmpty() || password.isEmpty()) return
        stateFlow.update { it.copy(busy = true, error = null) }
        viewModelScope.launch {
            try {
                val session =
                    dev.gesang.nativeclient.loginWithPassword(
                        endpoint = endpoint,
                        password = password,
                        deviceName = android.os.Build.MODEL ?: "android",
                    )
                val newClient = Client(endpoint, session.accessToken, BuildConfig.DEBUG)
                val config = withContext(Dispatchers.IO) { newClient.configuration() }
                val tokens =
                    dev.gesang.nativeclient.TokenSet(
                        accessToken = session.accessToken,
                        refreshToken = null,
                        expiresAtMs = null,
                    )
                val saved =
                    Account(
                        endpoint = endpoint,
                        tokens = tokens,
                        configuration = config,
                        ownerId = session.ownerId,
                    )
                accountJob.cancelAndJoin()
                withContext(Dispatchers.IO) { store.saveAccount(saved) }
                account = saved
                accountJob = SupervisorJob(viewModelScope.coroutineContext[Job])
                accountScope = CoroutineScope(viewModelScope.coroutineContext + accountJob)
                client = newClient
                clearActiveCommand()
                stateFlow.update {
                    it.copy(busy = false, error = null, connection = Connection.CONNECTING)
                }
                refresh()
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { it.copy(busy = false) }
                report(failure, R.string.error_authentication)
            }
        }
    }

    fun signInWithFingerprint(context: android.content.Context) {
        val endpoint = stateFlow.value.endpoint.trim().trimEnd('/')
        val activity = context as? androidx.fragment.app.FragmentActivity ?: return
        val keyId = uiPrefs.getString(BIOMETRIC_KEY_ID_PREF, null)?.takeIf { it.isNotBlank() }
        if (keyId == null || !dev.gesang.app.platform.BiometricKeyManager.hasEnrolledKey() || endpoint.isEmpty()) {
            stateFlow.update { it.copy(error = R.string.auth_biometrics_failed) }
            return
        }
        stateFlow.update { it.copy(busy = true, error = null) }
        viewModelScope.launch {
            try {
                val challenge =
                    dev.gesang.nativeclient.requestAndroidLoginChallenge(
                        endpoint = endpoint,
                        keyId = keyId,
                    )
                val signature = dev.gesang.app.platform.BiometricKeyManager.prepareSignature()
                val promptInfo =
                    androidx.biometric.BiometricPrompt.PromptInfo.Builder()
                        .setTitle(context.getString(R.string.auth_biometrics_prompt_title))
                        .setSubtitle(context.getString(R.string.auth_biometrics_prompt_subtitle))
                        .setNegativeButtonText(context.getString(R.string.auth_biometrics_cancel))
                        .build()
                val prompt =
                    androidx.biometric.BiometricPrompt(
                        activity,
                        androidx.core.content.ContextCompat.getMainExecutor(context),
                        object : androidx.biometric.BiometricPrompt.AuthenticationCallback() {
                            override fun onAuthenticationSucceeded(
                                result: androidx.biometric.BiometricPrompt.AuthenticationResult
                            ) {
                                val sigObj = result.cryptoObject?.signature ?: return
                                val challengeBytes =
                                    android.util.Base64.decode(
                                        challenge.challengeB64,
                                        android.util.Base64.DEFAULT,
                                    )
                                val payload = challengeBytes + "|login|".encodeToByteArray()
                                val sigB64 =
                                    dev.gesang.app.platform.BiometricKeyManager.signMessage(
                                        sigObj,
                                        payload,
                                    )
                                viewModelScope.launch {
                                    try {
                                        val outcome =
                                            dev.gesang.nativeclient.verifyAndroidBiometricChallenge(
                                                endpoint = endpoint,
                                                challengeId = challenge.challengeId,
                                                keyId = keyId,
                                                purpose = "login",
                                                signatureDerB64 = sigB64,
                                            )
                                        val accessToken = outcome.accessToken ?: throw IllegalStateException()
                                        val ownerId = outcome.ownerId ?: "owner"
                                        val newClient = Client(endpoint, accessToken, BuildConfig.DEBUG)
                                        val config = withContext(Dispatchers.IO) { newClient.configuration() }
                                        val tokens =
                                            dev.gesang.nativeclient.TokenSet(
                                                accessToken = accessToken,
                                                refreshToken = null,
                                                expiresAtMs = null,
                                            )
                                        val saved =
                                            Account(
                                                endpoint = endpoint,
                                                tokens = tokens,
                                                configuration = config,
                                                ownerId = ownerId,
                                            )
                                        accountJob.cancelAndJoin()
                                        withContext(Dispatchers.IO) { store.saveAccount(saved) }
                                        account = saved
                                        accountJob = SupervisorJob(viewModelScope.coroutineContext[Job])
                                        accountScope = CoroutineScope(viewModelScope.coroutineContext + accountJob)
                                        client = newClient
                                        clearActiveCommand()
                                        stateFlow.update {
                                            it.copy(busy = false, error = null, connection = Connection.CONNECTING)
                                        }
                                        refresh()
                                    } catch (failure: Exception) {
                                        if (failure is CancellationException) throw failure
                                        stateFlow.update { it.copy(busy = false) }
                                        report(failure, R.string.auth_biometrics_failed)
                                    }
                                }
                            }

                            override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                                stateFlow.update {
                                    it.copy(busy = false, error = R.string.auth_biometrics_failed)
                                }
                            }
                        },
                    )
                prompt.authenticate(
                    promptInfo,
                    androidx.biometric.BiometricPrompt.CryptoObject(signature),
                )
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                stateFlow.update { it.copy(busy = false) }
                report(failure, R.string.auth_biometrics_failed)
            }
        }
    }

    fun enrollFingerprintKey(context: android.content.Context) {
        val current = client ?: return
        val deviceName = android.os.Build.MODEL ?: "android"
        val endpoint = stateFlow.value.endpoint.trim().trimEnd('/')
        accountScope.launch {
            try {
                val publicKeyDerB64 =
                    dev.gesang.app.platform.BiometricKeyManager.generateKeyPair()
                val keyId =
                    current.registerAndroidBiometricKey(
                        deviceName = deviceName,
                        publicKeySpkiB64 = publicKeyDerB64,
                    )
                uiPrefs.edit()
                    .putString(BIOMETRIC_KEY_ID_PREF, keyId)
                    .putString(BIOMETRIC_ENDPOINT_PREF, endpoint)
                    .apply()
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                report(failure, R.string.auth_biometrics_failed)
            }
        }
    }

    /**
     * Prompts biometric verification for a server HTTP `428 StepUpRequired` challenge and invokes
     * `onReceipt` with the single-use `X-Gesang-Step-Up` token to retry the protected action.
     */
    fun promptStepUp(
        context: android.content.Context,
        actionScope: String,
        onReceipt: (String) -> Unit,
    ) {
        val current = client ?: return
        val activity = context as? androidx.fragment.app.FragmentActivity ?: return
        val keyId = uiPrefs.getString(BIOMETRIC_KEY_ID_PREF, null)?.takeIf { it.isNotBlank() } ?: return
        val endpoint = stateFlow.value.endpoint.trim().trimEnd('/')
        accountScope.launch {
            try {
                val challenge =
                    current.requestAndroidBiometricChallenge(
                        keyId = keyId,
                        purpose = "reauth",
                        actionScope = actionScope,
                    )
                val signature = dev.gesang.app.platform.BiometricKeyManager.prepareSignature()
                val promptInfo =
                    androidx.biometric.BiometricPrompt.PromptInfo.Builder()
                        .setTitle(context.getString(R.string.auth_biometrics_prompt_title))
                        .setSubtitle(context.getString(R.string.auth_biometrics_prompt_subtitle))
                        .setNegativeButtonText(context.getString(R.string.auth_biometrics_cancel))
                        .build()
                val prompt =
                    androidx.biometric.BiometricPrompt(
                        activity,
                        androidx.core.content.ContextCompat.getMainExecutor(context),
                        object : androidx.biometric.BiometricPrompt.AuthenticationCallback() {
                            override fun onAuthenticationSucceeded(
                                result: androidx.biometric.BiometricPrompt.AuthenticationResult
                            ) {
                                val sigObj = result.cryptoObject?.signature ?: return
                                val challengeBytes =
                                    android.util.Base64.decode(
                                        challenge.challengeB64,
                                        android.util.Base64.DEFAULT,
                                    )
                                val payload =
                                    challengeBytes + "|reauth|$actionScope".encodeToByteArray()
                                val sigB64 =
                                    dev.gesang.app.platform.BiometricKeyManager.signMessage(
                                        sigObj,
                                        payload,
                                    )
                                accountScope.launch {
                                    try {
                                        val outcome =
                                            dev.gesang.nativeclient.verifyAndroidBiometricChallenge(
                                                endpoint = endpoint,
                                                challengeId = challenge.challengeId,
                                                keyId = keyId,
                                                purpose = "reauth",
                                                signatureDerB64 = sigB64,
                                            )
                                        val receipt = outcome.stepUpReceipt ?: return@launch
                                        onReceipt(receipt)
                                    } catch (failure: Exception) {
                                        if (failure is CancellationException) throw failure
                                        report(failure, R.string.auth_biometrics_failed)
                                    }
                                }
                            }

                            override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                                stateFlow.update { it.copy(error = R.string.auth_biometrics_failed) }
                            }
                        },
                    )
                prompt.authenticate(
                    promptInfo,
                    androidx.biometric.BiometricPrompt.CryptoObject(signature),
                )
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                report(failure, R.string.auth_biometrics_failed)
            }
        }
    }

    private fun key(record: String): String {
        return accountRecordKey(account?.endpoint, account?.ownerId, record)
    }

    private fun report(failure: Exception, fallback: Int = R.string.error_unavailable) {
        if (failure is CancellationException) throw failure
        val error =
            when (failure) {
                is ClientException.AuthenticationRequired -> R.string.error_authentication
                is ClientException.PermissionDenied -> R.string.error_permission
                is ClientException.Conflict -> R.string.error_conflict
                is ClientException.InvalidAddress -> R.string.error_address
                is ClientException.InvalidResponse -> R.string.error_response
                is ClientException.ConnectionUnavailable -> R.string.error_connection
                else -> fallback
            }
        stateFlow.update { previous ->
            previous.copy(
                error = error,
                connection =
                    when (failure) {
                        is ClientException.AuthenticationRequired -> Connection.SIGNED_OUT
                        is ClientException.ConnectionUnavailable -> Connection.OFFLINE
                        else -> previous.connection
                    },
            )
        }
    }
}
