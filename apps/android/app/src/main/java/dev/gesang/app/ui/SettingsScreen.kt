package dev.gesang.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.gesang.app.AppState
import dev.gesang.app.AppViewModel
import dev.gesang.app.R
import dev.gesang.app.platform.PushPhase
import dev.gesang.app.ui.theme.LocalGesangColors
import dev.gesang.app.ui.theme.ThemeMode
import dev.gesang.nativeclient.NodeStatusView
import dev.gesang.nativeclient.NodeView

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SettingsScreen(
    state: AppState,
    model: AppViewModel,
    onOpenNotifications: () -> Unit,
    onOpenConnection: () -> Unit,
    onOpenPermission: () -> Unit,
    onOpenLearning: () -> Unit,
    onOpenModels: () -> Unit,
    onSignOut: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = LocalGesangColors.current
    var showDeliveryGuide by remember { mutableStateOf(false) }
    var revokeTarget by remember { mutableStateOf<NodeView?>(null) }

    Column(modifier = modifier.fillMaxSize().background(colors.canvas)) {
        Text(
            text = stringResource(R.string.tab_settings),
            style = MaterialTheme.typography.titleLarge,
            color = colors.inkPrimary,
            modifier =
                Modifier.fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 16.dp)
                    .semantics { heading() },
        )

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(horizontal = 16.dp, vertical = 4.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            val (_, sduiSettingsCards) =
                parseSduiBannerAndCards(state.uiBootstrapJson, "settings_top")
            if (sduiSettingsCards.isNotEmpty()) {
                item {
                    val context = androidx.compose.ui.platform.LocalContext.current
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        sduiSettingsCards.forEach { card ->
                            SduiCardView(
                                cardJson = card,
                                onAction = { method, path, body ->
                                    model.executeSduiAction(context, method, path, body)
                                },
                            )
                        }
                    }
                }
            }
            if (state.otaAvailableVersionName != null) {
                item {
                    val context = androidx.compose.ui.platform.LocalContext.current
                    SettingsSection(title = stringResource(R.string.ota_update_title)) {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(16.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Text(
                                text =
                                    stringResource(
                                        R.string.ota_update_versions,
                                        dev.gesang.app.BuildConfig.VERSION_NAME,
                                        state.otaAvailableVersionName,
                                    ),
                                style = MaterialTheme.typography.bodyMedium,
                                color = colors.inkPrimary,
                            )
                            state.otaMessageRes?.let { msgRes ->
                                Text(
                                    text = stringResource(msgRes),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = colors.inkSecondary,
                                )
                            }
                            Button(
                                onClick = { model.performAppUpdate(context) },
                                enabled = !state.otaDownloading,
                                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                            ) {
                                Text(
                                    text =
                                        if (state.otaDownloading) {
                                            stringResource(R.string.ota_update_downloading)
                                        } else {
                                            stringResource(R.string.ota_update_now)
                                        }
                                )
                            }
                        }
                    }
                }
            }

            // 1. Appearance (System / Light / Dark).
            item {
                SettingsSection(title = stringResource(R.string.settings_appearance)) {
                    Row(
                        modifier =
                            Modifier.fillMaxWidth()
                                .padding(12.dp)
                                .clip(RoundedCornerShape(10.dp))
                                .background(colors.surfaceSubtle)
                                .padding(4.dp),
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        listOf(
                            ThemeMode.SYSTEM to R.string.theme_system,
                            ThemeMode.LIGHT to R.string.theme_light,
                            ThemeMode.DARK to R.string.theme_dark,
                        ).forEach { (mode, labelRes) ->
                            val selected = state.themeMode == mode
                            Surface(
                                modifier =
                                    Modifier.weight(1f)
                                        .heightIn(min = 48.dp)
                                        .widthIn(min = 48.dp)
                                        .clickable { model.setThemeMode(mode) },
                                shape = RoundedCornerShape(8.dp),
                                color = if (selected) colors.surface else colors.surfaceSubtle,
                                border =
                                    if (selected) BorderStroke(1.dp, colors.hairline) else null,
                            ) {
                                Box(
                                    modifier = Modifier.padding(vertical = 9.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        text = stringResource(labelRes),
                                        style = MaterialTheme.typography.labelMedium,
                                        color =
                                            if (selected) colors.inkPrimary
                                            else colors.inkSecondary,
                                    )
                                }
                            }
                        }
                    }
                }
            }

            // 2. Notifications (No-GMS UnifiedPush).
            item {
                SettingsSection(title = stringResource(R.string.settings_notifications)) {
                    SettingsRow(
                        title = stringResource(R.string.notifications),
                        subtitle = pushPhaseLabel(state.pushPhase),
                        onClick = onOpenNotifications,
                    )
                    HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                    SettingsRow(
                        title = stringResource(R.string.bg_delivery_guide_title),
                        subtitle = stringResource(R.string.bg_delivery_guide_subtitle),
                        onClick = { showDeliveryGuide = true },
                    )
                }
            }

            // 3. Enrolled Nodes (1..N).
            item {
                SettingsSection(
                    title = stringResource(R.string.settings_nodes, state.nodes.size)
                ) {
                    if (state.nodes.isEmpty()) {
                        Text(
                            text = stringResource(R.string.fleet_empty_title),
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.inkTertiary,
                            modifier = Modifier.padding(16.dp),
                        )
                    } else {
                        state.nodes.forEachIndexed { index, node ->
                            if (index > 0) {
                                HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                            }
                            Row(
                                modifier =
                                    Modifier.fillMaxWidth()
                                        .padding(horizontal = 16.dp, vertical = 12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Box(
                                    modifier =
                                        Modifier.size(6.dp)
                                            .clip(CircleShape)
                                            .background(
                                                if (node.status == NodeStatusView.ONLINE)
                                                    colors.semanticDone
                                                else colors.inkTertiary
                                            )
                                )
                                Spacer(Modifier.width(12.dp))
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = node.name,
                                        style = MaterialTheme.typography.bodyLarge,
                                        color = colors.inkPrimary,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                    val meta =
                                        buildList {
                                                if (node.version.isNotBlank()) add("v${node.version}")
                                                addAll(node.tags)
                                            }
                                            .joinToString(" · ")
                                    if (meta.isNotEmpty()) {
                                        Text(
                                            text = meta,
                                            style = MaterialTheme.typography.bodySmall,
                                            color = colors.inkSecondary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                }
                                val revokeLabel = stringResource(R.string.revoke_node_action)
                                TextButton(
                                    onClick = { revokeTarget = node },
                                    enabled = state.revokingNodeId == null,
                                    modifier =
                                        Modifier.semantics {
                                            contentDescription = "$revokeLabel ${node.name}"
                                        },
                                ) {
                                    Text(
                                        text = revokeLabel,
                                        style = MaterialTheme.typography.labelLarge,
                                        color = colors.semanticDanger,
                                    )
                                }
                            }
                        }
                    }
                }
            }

            // 4. Cloud Agent.
            item {
                SettingsSection(title = stringResource(R.string.cloud_agent_title)) {
                    SettingsRow(
                        title = stringResource(R.string.cloud_connection),
                        subtitle = state.endpoint.ifBlank { null },
                        onClick = onOpenConnection,
                    )
                    HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                    SettingsRow(
                        title = stringResource(R.string.permission_title),
                        onClick = onOpenPermission,
                    )
                    HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                    SettingsRow(
                        title = stringResource(R.string.learning_settings),
                        onClick = onOpenLearning,
                    )
                    HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                    SettingsRow(
                        title = stringResource(R.string.models_title),
                        onClick = onOpenModels,
                    )
                    HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                    Row(
                        modifier =
                            Modifier.fillMaxWidth()
                                .heightIn(min = 48.dp)
                                .clickable { onSignOut() }
                                .padding(horizontal = 16.dp, vertical = 14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = stringResource(R.string.sign_out),
                            style = MaterialTheme.typography.bodyLarge,
                            color = colors.semanticDanger,
                        )
                    }
                }
            }

            item {
                val context = androidx.compose.ui.platform.LocalContext.current
                val enrolled = remember {
                    runCatching { dev.gesang.app.platform.BiometricKeyManager.hasEnrolledKey() }
                        .getOrDefault(false)
                }
                SettingsSection(title = stringResource(R.string.auth_enable_biometrics)) {
                    SettingsRow(
                        title = stringResource(R.string.auth_enable_biometrics),
                        subtitle =
                            if (enrolled) stringResource(R.string.auth_biometrics_enrolled)
                            else null,
                        onClick = { model.enrollFingerprintKey(context) },
                    )
                }
            }

            item { Spacer(Modifier.height(16.dp)) }
        }
    }

    if (showDeliveryGuide) {
        ModalBottomSheet(
            onDismissRequest = { showDeliveryGuide = false },
            containerColor = colors.surface,
            shape = RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp),
        ) {
            Column(
                modifier = Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text(
                    text = stringResource(R.string.bg_delivery_guide_title),
                    style = MaterialTheme.typography.titleLarge,
                    color = colors.inkPrimary,
                )
                Text(
                    text = stringResource(R.string.bg_delivery_guide_body),
                    style = MaterialTheme.typography.bodyLarge,
                    color = colors.inkSecondary,
                )
                Spacer(Modifier.height(12.dp))
            }
        }
    }

    revokeTarget?.let { target ->
        AlertDialog(
            onDismissRequest = { revokeTarget = null },
            containerColor = colors.surface,
            title = {
                Text(
                    text = stringResource(R.string.revoke_node_confirm_title, target.name),
                    style = MaterialTheme.typography.titleSmall,
                    color = colors.inkPrimary,
                )
            },
            text = {
                Text(
                    text = stringResource(R.string.revoke_node_confirm_body),
                    style = MaterialTheme.typography.bodyLarge,
                    color = colors.inkSecondary,
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        model.revokeNode(target.nodeId)
                        revokeTarget = null
                    }
                ) {
                    Text(
                        text = stringResource(R.string.revoke_node_action),
                        color = colors.semanticDanger,
                    )
                }
            },
            dismissButton = {
                TextButton(onClick = { revokeTarget = null }) {
                    Text(
                        text = stringResource(R.string.cancel_action),
                        color = colors.inkSecondary,
                    )
                }
            },
        )
    }
}

@Composable
private fun SettingsSection(title: String, content: @Composable ColumnScope.() -> Unit) {
    val colors = LocalGesangColors.current
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(
            text = title,
            style = MaterialTheme.typography.labelMedium,
            color = colors.inkSecondary,
            modifier = Modifier.padding(horizontal = 4.dp),
        )
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(12.dp),
            color = colors.surface,
            border = BorderStroke(1.dp, colors.hairline),
        ) {
            Column(content = content)
        }
    }
}

@Composable
private fun SettingsRow(
    title: String,
    subtitle: String? = null,
    onClick: () -> Unit,
) {
    val colors = LocalGesangColors.current
    Row(
        modifier =
            Modifier.fillMaxWidth()
                .heightIn(min = 48.dp)
                .clickable { onClick() }
                .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyLarge,
                color = colors.inkPrimary,
            )
            if (!subtitle.isNullOrBlank()) {
                Spacer(Modifier.height(2.dp))
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.inkSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        Icon(
            painter = painterResource(R.drawable.ic_chevron_right),
            contentDescription = null,
            tint = colors.inkTertiary,
            modifier = Modifier.size(18.dp),
        )
    }
}

@Composable
private fun pushPhaseLabel(phase: PushPhase): String =
    when (phase) {
        PushPhase.OFF -> stringResource(R.string.notification_off)
        PushPhase.PERMISSION_REQUIRED -> stringResource(R.string.notification_permission_required)
        PushPhase.REGISTERING -> stringResource(R.string.notification_registering)
        PushPhase.SERVER_PENDING -> stringResource(R.string.notification_server_pending)
        PushPhase.REGISTERED -> stringResource(R.string.notification_registered)
        PushPhase.REVOCATION_PENDING -> stringResource(R.string.notification_revocation_pending)
        PushPhase.UNAVAILABLE -> stringResource(R.string.notification_distributor_missing)
    }
