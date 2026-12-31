package dev.gesang.app.ui

import android.text.format.DateUtils
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.gesang.app.AppState
import dev.gesang.app.AppViewModel
import dev.gesang.app.R
import dev.gesang.app.ui.theme.LocalGesangColors
import dev.gesang.nativeclient.NodeOsView
import dev.gesang.nativeclient.NodeStatusView
import dev.gesang.nativeclient.NodeView
import dev.gesang.nativeclient.RemoteSessionStatusView
import dev.gesang.nativeclient.RemoteSessionView
import dev.gesang.nativeclient.SessionAdapterView

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun FleetScreen(
    state: AppState,
    model: AppViewModel,
    onOpenCloudAgent: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = LocalGesangColors.current
    var showSpawnSheet by remember { mutableStateOf(false) }
    val expandedNodes = remember { mutableStateMapOf<String, Boolean>() }

    val allTags =
        remember(state.nodes) {
            state.nodes.flatMap { it.tags }.map { it.trim() }.filter { it.isNotEmpty() }.distinct().sorted()
        }
    val onlineNodes = remember(state.nodes) { state.nodes.filter { it.status == NodeStatusView.ONLINE } }
    val filteredNodes =
        remember(state.nodes, state.onlineNodesOnly, state.selectedTagFilter) {
            state.nodes
                .filter { node ->
                    val onlineOk = !state.onlineNodesOnly || node.status == NodeStatusView.ONLINE
                    val tagOk =
                        state.selectedTagFilter == null ||
                            node.tags.any { it == state.selectedTagFilter }
                    onlineOk && tagOk
                }
                .sortedWith(
                    compareBy<NodeView> { if (it.status == NodeStatusView.ONLINE) 0 else 1 }
                        .thenBy { it.name.lowercase() }
                )
        }
    val sessionsByNode =
        remember(state.remoteSessions) { state.remoteSessions.groupBy { it.nodeId } }

    Column(modifier = modifier.fillMaxSize().background(colors.canvas)) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp, top = 16.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = stringResource(R.string.tab_fleet),
                style = MaterialTheme.typography.titleLarge,
                color = colors.inkPrimary,
                modifier = Modifier.weight(1f).semantics { heading() },
            )
            IconButton(
                onClick = { showSpawnSheet = true },
                enabled = onlineNodes.isNotEmpty(),
            ) {
                Icon(
                    painter = painterResource(R.drawable.ic_plus),
                    contentDescription = stringResource(R.string.spawn_session_title),
                    tint = if (onlineNodes.isNotEmpty()) colors.inkPrimary else colors.inkTertiary,
                    modifier = Modifier.size(20.dp),
                )
            }
            IconButton(onClick = { model.refreshHub() }) {
                Icon(
                    painter = painterResource(R.drawable.ic_refresh_cw),
                    contentDescription = stringResource(R.string.refresh_action),
                    tint = colors.inkSecondary,
                    modifier = Modifier.size(20.dp),
                )
            }
        }

        val (_, sduiFleetCards) =
            remember(state.uiBootstrapJson) {
                parseSduiBannerAndCards(state.uiBootstrapJson, "fleet_top")
            }
        if (sduiFleetCards.isNotEmpty()) {
            val ctx = androidx.compose.ui.platform.LocalContext.current
            Column(
                modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                sduiFleetCards.forEach { card ->
                    SduiCardView(
                        cardJson = card,
                        onAction = { method, path, body ->
                            model.executeSduiAction(ctx, method, path, body)
                        },
                    )
                }
            }
        }

        // Dynamic filter chip bar (All, Online, plus tags reported by connected nodes).
        Row(
            modifier =
                Modifier.fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            QuietFilterChip(
                label = stringResource(R.string.filter_all),
                selected = !state.onlineNodesOnly && state.selectedTagFilter == null,
                onClick = {
                    if (state.onlineNodesOnly) model.toggleOnlineNodesOnly()
                    model.selectTagFilter(null)
                },
            )
            QuietFilterChip(
                label = stringResource(R.string.filter_online),
                selected = state.onlineNodesOnly,
                onClick = { model.toggleOnlineNodesOnly() },
            )
            allTags.forEach { tag ->
                QuietFilterChip(
                    label = tag,
                    selected = state.selectedTagFilter == tag,
                    onClick = {
                        model.selectTagFilter(if (state.selectedTagFilter == tag) null else tag)
                    },
                )
            }
        }

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(horizontal = 16.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (filteredNodes.isEmpty()) {
                item {
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                        color = colors.surface,
                        border = BorderStroke(1.dp, colors.hairline),
                    ) {
                        Column(modifier = Modifier.padding(20.dp)) {
                            Text(
                                text = stringResource(R.string.fleet_empty_title),
                                style = MaterialTheme.typography.titleSmall,
                                color = colors.inkPrimary,
                            )
                            Spacer(Modifier.height(4.dp))
                            Text(
                                text = stringResource(R.string.fleet_empty_body),
                                style = MaterialTheme.typography.bodySmall,
                                color = colors.inkSecondary,
                            )
                        }
                    }
                }
            } else {
                filteredNodes.forEach { node ->
                    val nodeSessions = sessionsByNode[node.nodeId].orEmpty()
                    val isOnline = node.status == NodeStatusView.ONLINE
                    val isExpanded = expandedNodes[node.nodeId] ?: isOnline
                    item(key = "node:${node.nodeId}") {
                        NodeGroupCard(
                            node = node,
                            sessions = nodeSessions,
                            expanded = isExpanded,
                            onToggle = { expandedNodes[node.nodeId] = !isExpanded },
                            onSelectSession = { session ->
                                model.openRemoteSession(session.nodeId, session.sessionId)
                            },
                        )
                    }
                }
            }

            // Quiet link to existing Cloud Agent (Chopin) goals.
            item(key = "cloud_agent_link") {
                Surface(
                    modifier = Modifier.fillMaxWidth().clickable { onOpenCloudAgent() },
                    shape = RoundedCornerShape(12.dp),
                    color = colors.surface,
                    border = BorderStroke(1.dp, colors.hairline),
                ) {
                    Row(
                        modifier = Modifier.padding(16.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(
                            painter = painterResource(R.drawable.ic_cloud),
                            contentDescription = null,
                            tint = colors.inkSecondary,
                            modifier = Modifier.size(20.dp),
                        )
                        Spacer(Modifier.width(12.dp))
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = stringResource(R.string.cloud_agent_title),
                                style = MaterialTheme.typography.titleSmall,
                                color = colors.inkPrimary,
                            )
                            Text(
                                text = stringResource(R.string.cloud_agent_subtitle, state.goals.size),
                                style = MaterialTheme.typography.bodySmall,
                                color = colors.inkSecondary,
                            )
                        }
                        Icon(
                            painter = painterResource(R.drawable.ic_chevron_right),
                            contentDescription = null,
                            tint = colors.inkTertiary,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }
            }
            item { Spacer(Modifier.height(16.dp)) }
        }
    }

    if (showSpawnSheet && onlineNodes.isNotEmpty()) {
        SpawnSessionSheet(
            onlineNodes = onlineNodes,
            busy = state.spawningSession,
            errorRes = state.spawnError,
            onDismiss = {
                model.clearSpawnError()
                showSpawnSheet = false
            },
            onSubmit = { nodeId, adapter, workspace, prompt, title ->
                model.spawnRemoteSession(
                    nodeId = nodeId,
                    adapter = adapter,
                    workspace = workspace,
                    prompt = prompt,
                    title = title,
                    onSuccess = { showSpawnSheet = false },
                )
            },
        )
    }
}

@Composable
private fun QuietFilterChip(label: String, selected: Boolean, onClick: () -> Unit) {
    val colors = LocalGesangColors.current
    Surface(
        modifier = Modifier.heightIn(min = 48.dp).widthIn(min = 48.dp).clickable { onClick() },
        shape = RoundedCornerShape(10.dp),
        color = if (selected) colors.accentSoft else colors.surface,
        border = BorderStroke(1.dp, if (selected) colors.accent else colors.hairline),
    ) {
        Box(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 9.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.labelMedium,
                color = if (selected) colors.accent else colors.inkSecondary,
            )
        }
    }
}

@Composable
private fun NodeGroupCard(
    node: NodeView,
    sessions: List<RemoteSessionView>,
    expanded: Boolean,
    onToggle: () -> Unit,
    onSelectSession: (RemoteSessionView) -> Unit,
) {
    val colors = LocalGesangColors.current
    val reducedMotion = rememberReducedMotion()
    val isOnline = node.status == NodeStatusView.ONLINE
    val rotation by
        animateFloatAsState(
            targetValue = if (expanded) 180f else 0f,
            animationSpec = if (reducedMotion) snap() else GesangMotion.settleSpring,
            label = "nodeChevronRotation",
        )
    val osLabel = if (node.os == NodeOsView.MACOS) "macOS" else "Linux"

    Surface(
        modifier = Modifier.fillMaxWidth().alpha(if (isOnline) 1f else 0.65f),
        shape = RoundedCornerShape(12.dp),
        color = colors.surface,
        border = BorderStroke(1.dp, colors.hairline),
    ) {
        Column {
            Row(
                modifier = Modifier.fillMaxWidth().clickable { onToggle() }.padding(16.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier =
                        Modifier.size(6.dp)
                            .clip(CircleShape)
                            .background(if (isOnline) colors.semanticDone else colors.inkTertiary)
                )
                Spacer(Modifier.width(10.dp))
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = node.name,
                        style = MaterialTheme.typography.titleSmall,
                        color = colors.inkPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text =
                            if (isOnline) {
                                stringResource(
                                    R.string.node_meta_online,
                                    osLabel,
                                    sessions.size.toLong(),
                                )
                            } else {
                                stringResource(R.string.node_meta_offline, osLabel)
                            },
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.inkSecondary,
                    )
                }
                Icon(
                    painter = painterResource(R.drawable.ic_chevron_down),
                    contentDescription = null,
                    tint = colors.inkTertiary,
                    modifier = Modifier.size(18.dp).rotate(rotation),
                )
            }

            AnimatedVisibility(
                visible = expanded,
                enter =
                    if (reducedMotion) fadeIn(tween(150))
                    else fadeIn(tween(150)) + expandVertically(GesangMotion.settleSizeSpring),
                exit =
                    if (reducedMotion) fadeOut(tween(150))
                    else fadeOut(tween(150)) + shrinkVertically(GesangMotion.settleSizeSpring),
            ) {
                Column {
                    if (sessions.isEmpty()) {
                        HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                        Text(
                            text = stringResource(R.string.node_no_sessions),
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.inkTertiary,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 14.dp),
                        )
                    } else {
                        sessions.forEach { session ->
                            HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                            SessionRow(
                                session = session,
                                onClick = { onSelectSession(session) },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SessionRow(session: RemoteSessionView, onClick: () -> Unit) {
    val colors = LocalGesangColors.current
    val dotColor =
        when (session.status) {
            RemoteSessionStatusView.WORKING -> colors.semanticWorking
            RemoteSessionStatusView.NEEDS_DECISION -> colors.semanticNeedsDecision
            RemoteSessionStatusView.DONE -> colors.semanticDone
            RemoteSessionStatusView.FAILED -> colors.semanticDanger
            RemoteSessionStatusView.IDLE -> colors.inkTertiary
        }
    val relative =
        DateUtils.getRelativeTimeSpanString(
                session.updatedAtMs,
                System.currentTimeMillis(),
                DateUtils.MINUTE_IN_MILLIS,
            )
            .toString()
    val metaParts = buildList {
        add(session.workspace)
        session.branch?.takeIf { it.isNotBlank() }?.let(::add)
        add(relative)
    }

    Row(
        modifier = Modifier.fillMaxWidth().clickable { onClick() }.padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(modifier = Modifier.size(6.dp).clip(CircleShape).background(dotColor))
        Spacer(Modifier.width(12.dp))
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = session.title,
                style = MaterialTheme.typography.bodyLarge,
                color = colors.inkPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(2.dp))
            Text(
                text = metaParts.joinToString(" · "),
                style = MaterialTheme.typography.bodySmall,
                color = colors.inkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (session.pendingDecisionCount > 0uL) {
            Spacer(Modifier.width(8.dp))
            Text(
                text = stringResource(R.string.session_pending_count, session.pendingDecisionCount.toInt()),
                style = MaterialTheme.typography.labelMedium,
                color = colors.semanticNeedsDecisionInk,
                modifier =
                    Modifier.clip(RoundedCornerShape(6.dp))
                        .background(colors.semanticNeedsDecisionBg)
                        .padding(horizontal = 8.dp, vertical = 3.dp),
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SpawnSessionSheet(
    onlineNodes: List<NodeView>,
    busy: Boolean,
    errorRes: Int?,
    onDismiss: () -> Unit,
    onSubmit: (String, SessionAdapterView, String, String, String?) -> Unit,
) {
    val colors = LocalGesangColors.current
    val reducedMotion = rememberReducedMotion()
    var selectedNodeId by remember { mutableStateOf(onlineNodes.first().nodeId) }
    val selectedNode = remember(onlineNodes, selectedNodeId) {
        onlineNodes.firstOrNull { it.nodeId == selectedNodeId } ?: onlineNodes.first()
    }
    val supportedAdapters = remember(selectedNode) {
        val caps = selectedNode.capabilities.toSet()
        buildList {
            if ("workspace_chat" in caps || "orca_chat" in caps) {
                add(SessionAdapterView.WORKSPACE_CHAT to R.string.adapter_workspace_chat)
            }
            if ("terminal_session" in caps || "orca_terminal" in caps) {
                add(SessionAdapterView.TERMINAL_SESSION to R.string.adapter_terminal_session)
            }
            if (
                "cli_agent" in caps ||
                    "lifecycle_hooks" in caps ||
                    "claude_hooks" in caps ||
                    isEmpty()
            ) {
                add(SessionAdapterView.CLI_AGENT to R.string.adapter_cli_agent)
            }
        }
    }
    var adapter by remember { mutableStateOf(supportedAdapters.first().first) }
    LaunchedEffect(supportedAdapters) {
        if (supportedAdapters.none { it.first == adapter }) {
            adapter = supportedAdapters.first().first
        }
    }
    var workspace by remember { mutableStateOf("") }
    var title by remember { mutableStateOf("") }
    var prompt by remember { mutableStateOf("") }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        containerColor = colors.surface,
        shape = RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp),
    ) {
        Column(
            modifier = Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                text = stringResource(R.string.spawn_session_title),
                style = MaterialTheme.typography.titleLarge,
                color = colors.inkPrimary,
            )
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                onlineNodes.forEach { node ->
                    QuietFilterChip(
                        label = node.name,
                        selected = node.nodeId == selectedNodeId,
                        onClick = { selectedNodeId = node.nodeId },
                    )
                }
            }
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                supportedAdapters.forEach { (kind, labelRes) ->
                    QuietFilterChip(
                        label = stringResource(labelRes),
                        selected = adapter == kind,
                        onClick = { adapter = kind },
                    )
                }
            }
            OutlinedTextField(
                value = workspace,
                onValueChange = { workspace = it },
                label = { Text(stringResource(R.string.spawn_workspace_label)) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = title,
                onValueChange = { title = it },
                label = { Text(stringResource(R.string.spawn_title_label)) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = prompt,
                onValueChange = { prompt = it },
                label = { Text(stringResource(R.string.spawn_prompt_label)) },
                minLines = 2,
                maxLines = 4,
                modifier = Modifier.fillMaxWidth(),
            )
            if (errorRes != null) {
                Text(
                    text = stringResource(errorRes),
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.semanticDanger,
                )
            }
            val interaction = remember { MutableInteractionSource() }
            Button(
                onClick = {
                    onSubmit(
                        selectedNodeId,
                        adapter,
                        workspace,
                        prompt,
                        title.takeIf { it.isNotBlank() },
                    )
                },
                enabled = !busy && workspace.isNotBlank() && prompt.isNotBlank(),
                interactionSource = interaction,
                shape = RoundedCornerShape(10.dp),
                colors =
                    ButtonDefaults.buttonColors(
                        containerColor = colors.accent,
                        contentColor = MaterialTheme.colorScheme.onPrimary,
                    ),
                modifier =
                    Modifier.fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .tactilePress(interaction, enabled = !busy, reducedMotion = reducedMotion),
            ) {
                Text(
                    text = stringResource(if (busy) R.string.spawn_launching else R.string.spawn_action),
                    style = MaterialTheme.typography.labelLarge,
                )
            }
            Spacer(Modifier.height(16.dp))
        }
    }
}
