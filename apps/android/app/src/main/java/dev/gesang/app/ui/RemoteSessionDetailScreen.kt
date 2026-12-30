package dev.gesang.app.ui

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.snap
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.gesang.app.AppState
import dev.gesang.app.AppViewModel
import dev.gesang.app.R
import dev.gesang.app.ui.theme.GesangMonoStyle
import dev.gesang.app.ui.theme.LocalGesangColors
import dev.gesang.nativeclient.RemoteSessionMessageView

@Composable
internal fun RemoteSessionDetailScreen(
    state: AppState,
    model: AppViewModel,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = LocalGesangColors.current
    val haptics = LocalHapticFeedback.current
    val reducedMotion = rememberReducedMotion()
    val key = state.selectedRemoteSession
    val session =
        remember(state.remoteSessions, key) {
            state.remoteSessions.firstOrNull {
                key != null && it.nodeId == key.nodeId && it.sessionId == key.sessionId
            }
        }
    val subtitle =
        if (session != null) {
            buildList {
                    add(session.nodeName)
                    add(session.workspace)
                    session.branch?.takeIf { it.isNotBlank() }?.let(::add)
                }
                .joinToString(" · ")
        } else {
            key?.sessionId.orEmpty()
        }

    Column(modifier = modifier.fillMaxSize().background(colors.canvas).imePadding()) {
        Surface(color = colors.surface) {
            Column {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 6.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconButton(onClick = onBack) {
                        Icon(
                            painter = painterResource(R.drawable.ic_arrow_left),
                            contentDescription = stringResource(R.string.back_action),
                            tint = colors.inkPrimary,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = session?.title ?: key?.sessionId.orEmpty(),
                            style = MaterialTheme.typography.titleSmall,
                            color = colors.inkPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = subtitle,
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.inkSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    IconButton(onClick = { model.refreshRemoteMessages() }) {
                        Icon(
                            painter = painterResource(R.drawable.ic_refresh_cw),
                            contentDescription = stringResource(R.string.refresh_action),
                            tint = colors.inkSecondary,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }
                HorizontalDivider(color = colors.hairline, thickness = 1.dp)
            }
        }

        if (state.remoteSessionError != null) {
            Text(
                text = stringResource(state.remoteSessionError),
                style = MaterialTheme.typography.bodySmall,
                color = colors.semanticDanger,
                modifier = Modifier.fillMaxWidth().background(colors.semanticDangerBg).padding(horizontal = 16.dp, vertical = 8.dp),
            )
        }

        LazyColumn(
            modifier = Modifier.weight(1f).fillMaxWidth(),
            contentPadding = PaddingValues(horizontal = 16.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (state.loadingRemoteMessages && state.remoteMessages.isEmpty()) {
                item {
                    Box(modifier = Modifier.fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator(modifier = Modifier.size(22.dp), strokeWidth = 2.dp, color = colors.accent)
                    }
                }
            } else if (state.remoteMessages.isEmpty()) {
                item {
                    Text(
                        text = stringResource(R.string.remote_messages_empty),
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.inkTertiary,
                        modifier = Modifier.padding(8.dp),
                    )
                }
            } else {
                items(state.remoteMessages, key = { it.id }) { msg ->
                    RemoteMessageEntry(msg)
                }
            }
        }

        // Pinned bottom composer.
        Surface(color = colors.surface) {
            Column {
                HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                Row(
                    modifier =
                        Modifier.fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    val composerHint = stringResource(R.string.remote_composer_hint)
                    Box(
                        modifier =
                            Modifier.weight(1f)
                                .clip(RoundedCornerShape(10.dp))
                                .background(colors.surfaceSubtle)
                                .padding(horizontal = 12.dp)
                    ) {
                        BasicTextField(
                            value = state.remoteDraft,
                            onValueChange = { model.editRemoteDraft(it) },
                            textStyle =
                                MaterialTheme.typography.bodyLarge.copy(color = colors.inkPrimary),
                            cursorBrush = SolidColor(colors.accent),
                            maxLines = 5,
                            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                            keyboardActions = KeyboardActions(onSend = { model.sendRemoteMessage() }),
                            modifier =
                                Modifier.fillMaxWidth()
                                    .heightIn(min = 48.dp)
                                    .semantics { contentDescription = composerHint },
                            decorationBox = { inner ->
                                Box(
                                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                                    contentAlignment = Alignment.CenterStart,
                                ) {
                                    if (state.remoteDraft.isEmpty()) {
                                        Text(
                                            text = composerHint,
                                            style = MaterialTheme.typography.bodyLarge,
                                            color = colors.inkTertiary,
                                        )
                                    }
                                    inner()
                                }
                            },
                        )
                    }
                    Spacer(Modifier.width(8.dp))
                    val sendInteraction = remember { MutableInteractionSource() }
                    val canSend = state.remoteDraft.isNotBlank() && !state.sendingRemoteMessage
                    Surface(
                        modifier =
                            Modifier.size(48.dp)
                                .tactilePress(sendInteraction, enabled = canSend, reducedMotion = reducedMotion)
                                .clickable(
                                    interactionSource = sendInteraction,
                                    indication = null,
                                    enabled = canSend,
                                ) {
                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    model.sendRemoteMessage()
                                },
                        shape = RoundedCornerShape(10.dp),
                        color = if (canSend) colors.accent else colors.surfaceSubtle,
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            if (state.sendingRemoteMessage) {
                                CircularProgressIndicator(
                                    modifier = Modifier.size(16.dp),
                                    strokeWidth = 2.dp,
                                    color = colors.inkSecondary,
                                )
                            } else {
                                Icon(
                                    painter = painterResource(R.drawable.ic_arrow_up),
                                    contentDescription = stringResource(R.string.send_action),
                                    tint =
                                        if (canSend) MaterialTheme.colorScheme.onPrimary
                                        else colors.inkTertiary,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun RemoteMessageEntry(message: RemoteSessionMessageView) {
    val colors = LocalGesangColors.current
    val reducedMotion = rememberReducedMotion()
    var expanded by remember(message.id) { mutableStateOf(false) }

    when (message.role.lowercase()) {
        "user" -> {
            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                Box(
                    modifier =
                        Modifier.widthIn(max = 300.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(colors.surfaceSubtle)
                            .padding(horizontal = 14.dp, vertical = 10.dp)
                ) {
                    SelectionContainer {
                        Text(
                            text = message.text,
                            style = MaterialTheme.typography.bodyLarge,
                            color = colors.inkPrimary,
                        )
                    }
                }
            }
        }
        "tool", "system" -> {
            Column(
                modifier =
                    Modifier.fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .background(colors.surfaceSubtle)
                        .animateContentSize(
                            animationSpec =
                                if (reducedMotion) snap() else GesangMotion.settleSizeSpring
                        )
                        .clickable { expanded = !expanded }
                        .padding(12.dp)
            ) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(
                        painter = painterResource(R.drawable.ic_terminal),
                        contentDescription = null,
                        tint = colors.inkSecondary,
                        modifier = Modifier.size(14.dp),
                    )
                    Spacer(Modifier.width(8.dp))
                    Text(
                        text = message.text,
                        style = GesangMonoStyle,
                        color = colors.inkSecondary,
                        maxLines = if (expanded) Int.MAX_VALUE else 3,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                }
            }
        }
        else -> {
            SelectionContainer {
                Text(
                    text = message.text,
                    style = MaterialTheme.typography.bodyLarge,
                    color = colors.inkPrimary,
                    modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
                )
            }
        }
    }
}
