package dev.gesang.app.ui

import android.text.format.DateUtils
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.snap
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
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
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.gesang.app.AppState
import dev.gesang.app.AppViewModel
import dev.gesang.app.ObservationConnection
import dev.gesang.app.R
import dev.gesang.app.ui.theme.GesangMonoStyle
import dev.gesang.app.ui.theme.LocalGesangColors
import dev.gesang.nativeclient.DecisionCardView
import dev.gesang.nativeclient.DecisionKindView
import dev.gesang.nativeclient.DecisionOptionStyleView
import dev.gesang.nativeclient.NodeStatusView

@Composable
internal fun InboxScreen(
    state: AppState,
    model: AppViewModel,
    onOpenFleet: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = LocalGesangColors.current
    val onlineCount = state.nodes.count { it.status == NodeStatusView.ONLINE }

    Column(modifier = modifier.fillMaxSize().background(colors.canvas)) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp, top = 16.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = stringResource(R.string.tab_inbox),
                style = MaterialTheme.typography.titleLarge,
                color = colors.inkPrimary,
                modifier = Modifier.weight(1f).semantics { heading() },
            )
            val dotColor =
                when (state.hubObservation) {
                    ObservationConnection.LIVE -> colors.semanticDone
                    ObservationConnection.CONNECTING -> colors.semanticNeedsDecision
                    ObservationConnection.OFFLINE -> colors.inkTertiary
                }
            Box(modifier = Modifier.size(6.dp).clip(CircleShape).background(dotColor))
            Spacer(Modifier.width(4.dp))
            IconButton(onClick = { model.refreshHub() }) {
                Icon(
                    painter = painterResource(R.drawable.ic_refresh_cw),
                    contentDescription = stringResource(R.string.refresh_action),
                    tint = colors.inkSecondary,
                    modifier = Modifier.size(20.dp),
                )
            }
        }

        Text(
            text = stringResource(R.string.inbox_summary, state.decisions.size, onlineCount),
            style = MaterialTheme.typography.bodySmall,
            color = colors.inkSecondary,
            modifier = Modifier.padding(horizontal = 20.dp, vertical = 2.dp),
        )

        val (sduiBanner, sduiInboxCards) =
            remember(state.uiBootstrapJson) {
                parseSduiBannerAndCards(state.uiBootstrapJson, "inbox_top")
            }
        if (!sduiBanner.isNullOrBlank()) {
            Surface(
                modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp),
                color = colors.surface,
                shape = RoundedCornerShape(8.dp),
                border = BorderStroke(1.dp, colors.borderHairline),
            ) {
                Text(
                    text = sduiBanner,
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.inkPrimary,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                )
            }
        }
        if (sduiInboxCards.isNotEmpty()) {
            val ctx = androidx.compose.ui.platform.LocalContext.current
            Column(
                modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                sduiInboxCards.forEach { card ->
                    SduiCardView(
                        cardJson = card,
                        onAction = { method, path, body ->
                            model.executeSduiAction(ctx, method, path, body)
                        },
                    )
                }
            }
        }

        Spacer(Modifier.height(10.dp))

        if (state.decisions.isEmpty()) {
            CalmInboxEmptyState(onlineCount = onlineCount, onOpenFleet = onOpenFleet)
        } else {
            val listState = rememberLazyListState()
            LaunchedEffect(state.focusedDecisionId, state.decisions) {
                val targetId = state.focusedDecisionId ?: return@LaunchedEffect
                val index = state.decisions.indexOfFirst { it.decisionId == targetId }
                if (index >= 0) {
                    listState.animateScrollToItem(index)
                }
            }
            LazyColumn(
                state = listState,
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(horizontal = 16.dp, vertical = 4.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                items(state.decisions, key = { it.decisionId }) { card ->
                    DecisionCard(
                        card = card,
                        focused = card.decisionId == state.focusedDecisionId,
                        confirmingNode = state.resolvingDecisions[card.decisionId],
                        errorRes = state.decisionErrors[card.decisionId],
                        onResolve = { optionId, freeText, approved ->
                            model.resolveDecision(
                                decisionId = card.decisionId,
                                optionId = optionId,
                                freeText = freeText,
                                approved = approved,
                            )
                        },
                    )
                }
                item { Spacer(Modifier.height(16.dp)) }
            }
        }
    }
}

@Composable
private fun CalmInboxEmptyState(onlineCount: Int, onOpenFleet: () -> Unit) {
    val colors = LocalGesangColors.current
    Column(
        modifier = Modifier.fillMaxSize().padding(horizontal = 32.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Box(
            modifier = Modifier.size(44.dp).clip(CircleShape).background(colors.accentSoft),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                painter = painterResource(R.drawable.ic_check),
                contentDescription = null,
                tint = colors.accent,
                modifier = Modifier.size(20.dp),
            )
        }
        Spacer(Modifier.height(14.dp))
        Text(
            text = stringResource(R.string.inbox_all_clear),
            style = MaterialTheme.typography.titleSmall,
            color = colors.inkPrimary,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = stringResource(R.string.inbox_online_ready, onlineCount),
            style = MaterialTheme.typography.bodySmall,
            color = colors.inkSecondary,
        )
        Spacer(Modifier.height(12.dp))
        TextButton(onClick = onOpenFleet) {
            Text(
                text = stringResource(R.string.inbox_open_fleet),
                style = MaterialTheme.typography.labelLarge,
                color = colors.accent,
            )
        }
    }
}

@Composable
private fun DecisionCard(
    card: DecisionCardView,
    focused: Boolean,
    confirmingNode: String?,
    errorRes: Int?,
    onResolve: (optionId: String?, freeText: String?, approved: Boolean?) -> Unit,
) {
    val colors = LocalGesangColors.current
    val haptics = LocalHapticFeedback.current
    val reducedMotion = rememberReducedMotion()
    var expanded by remember(card.decisionId) { mutableStateOf(false) }
    var replyText by remember(card.decisionId) { mutableStateOf("") }

    val borderColor = if (focused) colors.accent else colors.hairline
    val snippet =
        card.commandPreview?.takeIf { it.isNotBlank() }
            ?: card.detailJson.takeIf { it.isNotBlank() && it != "{}" }
    val shortSession =
        if (card.sessionId.length > 18) card.sessionId.take(16) + "…" else card.sessionId
    val relativeTime =
        DateUtils.getRelativeTimeSpanString(
                card.createdAtMs,
                System.currentTimeMillis(),
                DateUtils.MINUTE_IN_MILLIS,
            )
            .toString()

    Surface(
        modifier =
            Modifier.fillMaxWidth()
                .animateContentSize(
                    animationSpec = if (reducedMotion) snap() else GesangMotion.settleSizeSpring
                ),
        shape = RoundedCornerShape(12.dp),
        color = colors.surface,
        border = BorderStroke(1.dp, borderColor),
    ) {
        Column(modifier = Modifier.padding(16.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier =
                        Modifier.size(6.dp)
                            .clip(CircleShape)
                            .background(colors.semanticNeedsDecision)
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    text = "${card.nodeName} · $shortSession",
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.inkSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    text = relativeTime,
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.inkTertiary,
                )
            }

            Spacer(Modifier.height(10.dp))

            Text(
                text = card.title,
                style = MaterialTheme.typography.titleSmall,
                color = colors.inkPrimary,
            )
            Spacer(Modifier.height(2.dp))
            Text(
                text = decisionKindLabel(card.kind),
                style = MaterialTheme.typography.bodySmall,
                color = colors.inkTertiary,
            )

            Spacer(Modifier.height(8.dp))

            Text(
                text = card.summary,
                style = MaterialTheme.typography.bodyLarge,
                color = colors.inkPrimary,
            )

            if (snippet != null) {
                val canExpand = snippet.length > 180 || snippet.count { it == '\n' } >= 5
                Spacer(Modifier.height(12.dp))
                Column(
                    modifier =
                        Modifier.fillMaxWidth()
                            .clip(RoundedCornerShape(8.dp))
                            .background(colors.surfaceSubtle)
                            .then(
                                if (canExpand) {
                                    Modifier.heightIn(min = 48.dp)
                                        .clickable { expanded = !expanded }
                                } else {
                                    Modifier
                                }
                            )
                            .padding(12.dp)
                ) {
                    Text(
                        text = snippet,
                        style = GesangMonoStyle,
                        color = colors.inkPrimary,
                        maxLines = if (expanded) Int.MAX_VALUE else 6,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (canExpand) {
                        Spacer(Modifier.height(6.dp))
                        Text(
                            text =
                                stringResource(
                                    if (expanded) R.string.show_less else R.string.show_more
                                ),
                            style = MaterialTheme.typography.labelMedium,
                            color = colors.accent,
                        )
                    }
                }
            }

            if (errorRes != null) {
                Spacer(Modifier.height(10.dp))
                Text(
                    text = stringResource(errorRes),
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.semanticDanger,
                )
            }

            Spacer(Modifier.height(14.dp))

            if (confirmingNode != null) {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(16.dp),
                        strokeWidth = 2.dp,
                        color = colors.accent,
                    )
                    Spacer(Modifier.width(10.dp))
                    Text(
                        text = stringResource(R.string.decision_confirming, confirmingNode),
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.inkSecondary,
                    )
                }
            } else {
                // Mutually exclusive option buckets so every option renders exactly once.
                val destructiveOptions =
                    card.options.filter { it.style == DecisionOptionStyleView.DESTRUCTIVE }
                val nonDestructive =
                    card.options.filter { it.style != DecisionOptionStyleView.DESTRUCTIVE }
                val recommended =
                    nonDestructive.firstOrNull { it.id == card.recommendedOptionId }
                        ?: nonDestructive.firstOrNull {
                            it.style == DecisionOptionStyleView.PRIMARY
                        }
                val otherChoices =
                    if (recommended != null) nonDestructive.filterNot { it.id == recommended.id }
                    else nonDestructive

                fun approvedFor(optionId: String, isDestructive: Boolean): Boolean? =
                    when {
                        isDestructive || optionId == "deny" -> false
                        card.kind == DecisionKindView.APPROVAL_FREEZE -> true
                        card.kind == DecisionKindView.TOOL_PERMISSION &&
                            (optionId == "allow" || optionId == "allow_session") -> true
                        else -> null
                    }

                if (card.options.isEmpty() && card.kind == DecisionKindView.APPROVAL_FREEZE) {
                    val approveLabel = stringResource(R.string.decision_approve)
                    val denyLabel = stringResource(R.string.decision_deny)
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        val approveInteraction = remember { MutableInteractionSource() }
                        Button(
                            onClick = {
                                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                onResolve(null, null, true)
                            },
                            interactionSource = approveInteraction,
                            shape = RoundedCornerShape(10.dp),
                            colors =
                                ButtonDefaults.buttonColors(
                                    containerColor = colors.accent,
                                    contentColor = MaterialTheme.colorScheme.onPrimary,
                                ),
                            modifier =
                                Modifier.weight(1f)
                                    .heightIn(min = 48.dp)
                                    .semantics {
                                        contentDescription = "$approveLabel: ${card.title}"
                                    }
                                    .tactilePress(approveInteraction, reducedMotion = reducedMotion),
                        ) {
                            Text(
                                text = approveLabel,
                                style = MaterialTheme.typography.labelLarge,
                            )
                        }
                        TextButton(
                            onClick = {
                                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                onResolve(null, null, false)
                            },
                            modifier =
                                Modifier.heightIn(min = 48.dp).semantics {
                                    contentDescription = "$denyLabel: ${card.title}"
                                },
                        ) {
                            Text(
                                text = denyLabel,
                                style = MaterialTheme.typography.labelLarge,
                                color = colors.semanticDanger,
                            )
                        }
                    }
                } else if (card.options.isNotEmpty()) {
                    val stackVertically =
                        card.kind == DecisionKindView.CHOICE ||
                            otherChoices.size > 1 ||
                            destructiveOptions.size > 1
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        if (recommended != null) {
                            val interaction = remember(recommended.id) { MutableInteractionSource() }
                            Button(
                                onClick = {
                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    onResolve(
                                        recommended.id,
                                        null,
                                        approvedFor(recommended.id, isDestructive = false),
                                    )
                                },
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
                                        .semantics {
                                            contentDescription =
                                                "${recommended.label}: ${card.title}"
                                        }
                                        .tactilePress(interaction, reducedMotion = reducedMotion),
                            ) {
                                Text(
                                    text = recommended.label,
                                    style = MaterialTheme.typography.labelLarge,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }

                        if (stackVertically) {
                            otherChoices.forEach { option ->
                                val interaction = remember(option.id) { MutableInteractionSource() }
                                OutlinedButton(
                                    onClick = {
                                        haptics.performHapticFeedback(
                                            HapticFeedbackType.TextHandleMove
                                        )
                                        onResolve(
                                            option.id,
                                            null,
                                            approvedFor(option.id, isDestructive = false),
                                        )
                                    },
                                    interactionSource = interaction,
                                    shape = RoundedCornerShape(10.dp),
                                    border = BorderStroke(1.dp, colors.hairline),
                                    modifier =
                                        Modifier.fillMaxWidth()
                                            .heightIn(min = 48.dp)
                                            .semantics {
                                                contentDescription =
                                                    "${option.label}: ${card.title}"
                                            }
                                            .tactilePress(
                                                interaction,
                                                reducedMotion = reducedMotion,
                                            ),
                                ) {
                                    Text(
                                        text = option.label,
                                        style = MaterialTheme.typography.labelLarge,
                                        color = colors.inkPrimary,
                                        maxLines = 2,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                            destructiveOptions.forEach { option ->
                                TextButton(
                                    onClick = {
                                        haptics.performHapticFeedback(
                                            HapticFeedbackType.TextHandleMove
                                        )
                                        onResolve(
                                            option.id,
                                            null,
                                            approvedFor(option.id, isDestructive = true),
                                        )
                                    },
                                    modifier =
                                        Modifier.fillMaxWidth()
                                            .heightIn(min = 48.dp)
                                            .semantics {
                                                contentDescription =
                                                    "${option.label}: ${card.title}"
                                            },
                                ) {
                                    Text(
                                        text = option.label,
                                        style = MaterialTheme.typography.labelLarge,
                                        color = colors.semanticDanger,
                                        maxLines = 2,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                        } else if (otherChoices.isNotEmpty() || destructiveOptions.isNotEmpty()) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                otherChoices.forEach { option ->
                                    val interaction =
                                        remember(option.id) { MutableInteractionSource() }
                                    OutlinedButton(
                                        onClick = {
                                            haptics.performHapticFeedback(
                                                HapticFeedbackType.TextHandleMove
                                            )
                                            onResolve(
                                                option.id,
                                                null,
                                                approvedFor(option.id, isDestructive = false),
                                            )
                                        },
                                        interactionSource = interaction,
                                        shape = RoundedCornerShape(10.dp),
                                        border = BorderStroke(1.dp, colors.hairline),
                                        modifier =
                                            Modifier.weight(1f)
                                                .heightIn(min = 48.dp)
                                                .semantics {
                                                    contentDescription =
                                                        "${option.label}: ${card.title}"
                                                }
                                                .tactilePress(
                                                    interaction,
                                                    reducedMotion = reducedMotion,
                                                ),
                                    ) {
                                        Text(
                                            text = option.label,
                                            style = MaterialTheme.typography.labelLarge,
                                            color = colors.inkPrimary,
                                            maxLines = 2,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                }
                                destructiveOptions.forEach { option ->
                                    TextButton(
                                        onClick = {
                                            haptics.performHapticFeedback(
                                                HapticFeedbackType.TextHandleMove
                                            )
                                            onResolve(
                                                option.id,
                                                null,
                                                approvedFor(option.id, isDestructive = true),
                                            )
                                        },
                                        modifier =
                                            Modifier.heightIn(min = 48.dp).semantics {
                                                contentDescription =
                                                    "${option.label}: ${card.title}"
                                            },
                                    ) {
                                        Text(
                                            text = option.label,
                                            style = MaterialTheme.typography.labelLarge,
                                            color = colors.semanticDanger,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }

                if (card.allowFreeText) {
                    val replyHint = stringResource(R.string.decision_reply_hint)
                    val sendLabel = stringResource(R.string.send_action)
                    Spacer(Modifier.height(10.dp))
                    Row(
                        modifier =
                            Modifier.fillMaxWidth()
                                .clip(RoundedCornerShape(10.dp))
                                .background(colors.surfaceSubtle)
                                .padding(start = 12.dp, end = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        BasicTextField(
                            value = replyText,
                            onValueChange = { replyText = it },
                            textStyle =
                                MaterialTheme.typography.bodyLarge.copy(color = colors.inkPrimary),
                            cursorBrush = SolidColor(colors.accent),
                            singleLine = true,
                            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                            keyboardActions =
                                KeyboardActions(
                                    onSend = {
                                        val trimmed = replyText.trim()
                                        if (trimmed.isNotEmpty()) {
                                            haptics.performHapticFeedback(
                                                HapticFeedbackType.TextHandleMove
                                            )
                                            onResolve(null, trimmed, null)
                                        }
                                    }
                                ),
                            modifier =
                                Modifier.weight(1f).heightIn(min = 48.dp).semantics {
                                    contentDescription = "$replyHint: ${card.title}"
                                },
                            decorationBox = { inner ->
                                Box(
                                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                                    contentAlignment = Alignment.CenterStart,
                                ) {
                                    if (replyText.isEmpty()) {
                                        Text(
                                            text = replyHint,
                                            style = MaterialTheme.typography.bodyLarge,
                                            color = colors.inkTertiary,
                                        )
                                    }
                                    inner()
                                }
                            },
                        )
                        IconButton(
                            onClick = {
                                val trimmed = replyText.trim()
                                if (trimmed.isNotEmpty()) {
                                    haptics.performHapticFeedback(
                                        HapticFeedbackType.TextHandleMove
                                    )
                                    onResolve(null, trimmed, null)
                                }
                            },
                            enabled = replyText.isNotBlank(),
                        ) {
                            Icon(
                                painter = painterResource(R.drawable.ic_arrow_up),
                                contentDescription = "$sendLabel: ${card.title}",
                                tint =
                                    if (replyText.isNotBlank()) colors.accent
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

@Composable
private fun decisionKindLabel(kind: DecisionKindView): String =
    when (kind) {
        DecisionKindView.TOOL_PERMISSION -> stringResource(R.string.decision_kind_tool_permission)
        DecisionKindView.CHOICE -> stringResource(R.string.decision_kind_choice)
        DecisionKindView.FREEFORM -> stringResource(R.string.decision_kind_freeform)
        DecisionKindView.APPROVAL_FREEZE -> stringResource(R.string.decision_kind_approval_freeze)
    }
