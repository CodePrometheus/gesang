package dev.gesang.app.ui

import android.text.format.DateUtils
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.snap
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.gesang.app.AppState
import dev.gesang.app.AppViewModel
import dev.gesang.app.MemorySegment
import dev.gesang.app.ObservationConnection
import dev.gesang.app.R
import dev.gesang.app.ui.theme.GesangMonoStyle
import dev.gesang.app.ui.theme.LocalGesangColors
import dev.gesang.nativeclient.LineageDocKindView
import dev.gesang.nativeclient.LineageDocStatusView
import dev.gesang.nativeclient.LineageDocView
import dev.gesang.nativeclient.MemoryCategoryView
import dev.gesang.nativeclient.MemoryRecordView

@Composable
internal fun MemoryScreen(
    state: AppState,
    model: AppViewModel,
    onSelectSegment: (MemorySegment) -> Unit = model::selectMemorySegment,
    modifier: Modifier = Modifier,
) {
    val colors = LocalGesangColors.current
    val reducedMotion = rememberReducedMotion()
    val driftedCount = state.lineageDocs.count { it.drifted }
    val statusDotColor =
        when (state.hubObservation) {
            ObservationConnection.LIVE -> colors.semanticDone
            ObservationConnection.CONNECTING -> colors.semanticNeedsDecision
            ObservationConnection.OFFLINE -> colors.inkTertiary
        }

    Column(modifier = modifier.fillMaxSize().background(colors.canvas)) {
        // Top header bar
        Row(
            modifier =
                Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp, top = 16.dp, bottom = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = stringResource(R.string.memory_title),
                style = MaterialTheme.typography.titleLarge,
                color = colors.inkPrimary,
                modifier = Modifier.semantics { heading() },
            )
            Spacer(Modifier.width(8.dp))
            Box(
                modifier =
                    Modifier.size(7.dp)
                        .background(color = statusDotColor, shape = CircleShape)
            )
            Spacer(Modifier.weight(1f))
            IconButton(
                onClick = { model.refreshMemoryHub() },
                modifier = Modifier.size(48.dp),
            ) {
                Icon(
                    painter = painterResource(R.drawable.ic_refresh_cw),
                    contentDescription = stringResource(R.string.refresh_action),
                    tint = colors.inkSecondary,
                    modifier = Modifier.size(20.dp),
                )
            }
        }

        // Single quiet summary line
        Row(
            modifier = Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text =
                    stringResource(
                        R.string.memory_summary,
                        state.memories.size,
                        state.lineageDocs.size,
                    ),
                style = MaterialTheme.typography.bodySmall,
                color = colors.inkSecondary,
            )
            if (driftedCount > 0) {
                Text(
                    text = stringResource(R.string.memory_summary_drifted, driftedCount),
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.semanticNeedsDecision,
                )
            }
        }

        Spacer(Modifier.height(12.dp))

        // Segmented control: Rules | Lineage
        Row(
            modifier =
                Modifier.fillMaxWidth()
                    .padding(horizontal = 20.dp)
                    .background(colors.surfaceSubtle, RoundedCornerShape(10.dp))
                    .padding(3.dp)
                    .selectableGroup(),
        ) {
            listOf(
                MemorySegment.RULES to R.string.memory_segment_rules,
                MemorySegment.LINEAGE to R.string.memory_segment_lineage,
            ).forEach { (segment, labelRes) ->
                val active = state.memorySegment == segment
                val interaction = remember { MutableInteractionSource() }
                Box(
                    modifier =
                        Modifier.weight(1f)
                            .heightIn(min = 48.dp)
                            .tactilePress(interaction, enabled = true, reducedMotion = reducedMotion)
                            .clip(RoundedCornerShape(8.dp))
                            .background(if (active) colors.surface else colors.surfaceSubtle)
                            .then(
                                if (active) {
                                    Modifier.border(
                                        1.dp,
                                        colors.hairline,
                                        RoundedCornerShape(8.dp),
                                    )
                                } else {
                                    Modifier
                                }
                            )
                            .selectable(
                                selected = active,
                                role = Role.Tab,
                                interactionSource = interaction,
                                indication = null,
                            ) { onSelectSegment(segment) },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = stringResource(labelRes),
                        style = MaterialTheme.typography.labelMedium,
                        color = if (active) colors.inkPrimary else colors.inkSecondary,
                    )
                }
            }
        }

        Spacer(Modifier.height(12.dp))

        when (state.memorySegment) {
            MemorySegment.RULES ->
                MemoryRulesSegment(
                    state = state,
                    model = model,
                    reducedMotion = reducedMotion,
                )
            MemorySegment.LINEAGE ->
                LineageSegment(
                    docs = state.lineageDocs,
                    loading = state.loadingLineage,
                    reducedMotion = reducedMotion,
                )
        }
    }
}

@Composable
private fun MemoryRulesSegment(
    state: AppState,
    model: AppViewModel,
    reducedMotion: Boolean,
) {
    val colors = LocalGesangColors.current
    val haptic = LocalHapticFeedback.current
    val displayedRecords =
        remember(state.memories, state.memorySearchHits, state.memoryCategoryFilter) {
            val base = state.memorySearchHits?.map { it.memory } ?: state.memories
            val filter = state.memoryCategoryFilter
            if (filter == null) base else base.filter { it.category == filter }
        }

    Column(modifier = Modifier.fillMaxSize()) {
        // Hairline-bordered cloud search box
        val searchHint = stringResource(R.string.memory_search_hint)
        Row(
            modifier =
                Modifier.fillMaxWidth()
                    .padding(horizontal = 20.dp)
                    .heightIn(min = 48.dp)
                    .background(colors.surface, RoundedCornerShape(10.dp))
                    .border(1.dp, colors.hairline, RoundedCornerShape(10.dp))
                    .padding(horizontal = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            BasicTextField(
                value = state.memorySearchQuery,
                onValueChange = model::updateMemorySearchQuery,
                singleLine = true,
                textStyle = MaterialTheme.typography.bodySmall.copy(color = colors.inkPrimary),
                cursorBrush = SolidColor(colors.accent),
                modifier =
                    Modifier.weight(1f)
                        .heightIn(min = 48.dp)
                        .semantics { contentDescription = searchHint },
                decorationBox = { inner ->
                    Box(
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                        contentAlignment = Alignment.CenterStart,
                    ) {
                        if (state.memorySearchQuery.isEmpty()) {
                            Text(
                                text = searchHint,
                                style = MaterialTheme.typography.bodySmall,
                                color = colors.inkTertiary,
                            )
                        }
                        inner()
                    }
                },
            )
            if (state.memorySearchQuery.isNotEmpty()) {
                Box(
                    modifier =
                        Modifier.heightIn(min = 48.dp)
                            .widthIn(min = 48.dp)
                            .clickable { model.updateMemorySearchQuery("") }
                            .padding(horizontal = 8.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = stringResource(R.string.cancel_action),
                        style = MaterialTheme.typography.labelMedium,
                        color = colors.inkSecondary,
                    )
                }
            }
        }

        Spacer(Modifier.height(10.dp))

        // Category filter chips
        Row(
            modifier =
                Modifier.fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 20.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            val filters =
                listOf(
                    null to R.string.filter_all,
                    MemoryCategoryView.RULE to R.string.memory_cat_rules,
                    MemoryCategoryView.DECISION to R.string.memory_cat_decisions,
                    MemoryCategoryView.PITFALL to R.string.memory_cat_pitfalls,
                    MemoryCategoryView.PREFERENCE to R.string.memory_cat_preferences,
                )
            filters.forEach { (category, labelRes) ->
                val active = state.memoryCategoryFilter == category
                val interaction = remember { MutableInteractionSource() }
                Box(
                    modifier =
                        Modifier.heightIn(min = 48.dp)
                            .widthIn(min = 48.dp)
                            .tactilePress(interaction, enabled = true, reducedMotion = reducedMotion)
                            .clip(RoundedCornerShape(8.dp))
                            .background(if (active) colors.accentSoft else colors.surface)
                            .border(
                                width = 1.dp,
                                color = if (active) colors.accent else colors.hairline,
                                shape = RoundedCornerShape(8.dp),
                            )
                            .clickable(interactionSource = interaction, indication = null) {
                                model.selectMemoryCategory(category)
                            }
                            .padding(horizontal = 12.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = stringResource(labelRes),
                        style = MaterialTheme.typography.labelMedium,
                        color = if (active) colors.accent else colors.inkSecondary,
                    )
                }
            }
        }

        // Inline distillation trigger + status line
        Row(
            modifier =
                Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            TextButton(
                onClick = {
                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    model.triggerMemoryDistill()
                },
                enabled = !state.distillingMemories,
                contentPadding = PaddingValues(horizontal = 4.dp, vertical = 4.dp),
                modifier = Modifier.heightIn(min = 48.dp),
            ) {
                if (state.distillingMemories) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(14.dp),
                        strokeWidth = 2.dp,
                        color = colors.accent,
                    )
                    Spacer(Modifier.width(8.dp))
                }
                Text(
                    text = stringResource(R.string.memory_distill_action),
                    style = MaterialTheme.typography.labelMedium,
                    color = colors.accent,
                )
            }
            state.lastDistillSummary?.let { summary ->
                Spacer(Modifier.width(8.dp))
                Text(
                    text =
                        stringResource(
                            R.string.memory_distill_result,
                            summary.decisionsScanned.toLong(),
                            summary.candidatesProposed.toLong(),
                            summary.weeklyRemaining.toLong(),
                        ),
                    style = GesangMonoStyle,
                    color = colors.inkTertiary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        if (state.loadingMemories && displayedRecords.isEmpty()) {
            Box(
                modifier = Modifier.fillMaxWidth().padding(32.dp),
                contentAlignment = Alignment.Center,
            ) {
                CircularProgressIndicator(
                    modifier = Modifier.size(22.dp),
                    strokeWidth = 2.dp,
                    color = colors.accent,
                )
            }
        } else if (displayedRecords.isEmpty()) {
            CalmEmptyState(
                title = stringResource(R.string.memory_empty_title),
                body = stringResource(R.string.memory_empty_body),
            )
        } else {
            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(horizontal = 20.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                items(displayedRecords, key = { it.memoryId }) { record ->
                    MemoryRuleCard(
                        record = record,
                        revoking = record.memoryId in state.revokingMemoryIds,
                        reducedMotion = reducedMotion,
                        onRevoke = { model.revokeMemory(record.memoryId) },
                    )
                }
            }
        }
    }
}

@Composable
private fun MemoryRuleCard(
    record: MemoryRecordView,
    revoking: Boolean,
    reducedMotion: Boolean,
    onRevoke: () -> Unit,
) {
    val colors = LocalGesangColors.current
    val haptic = LocalHapticFeedback.current
    var expanded by remember(record.memoryId) { mutableStateOf(false) }
    var confirmRevoke by remember(record.memoryId) { mutableStateOf(false) }
    val categoryColor =
        when (record.category) {
            MemoryCategoryView.RULE -> colors.accent
            MemoryCategoryView.DECISION -> colors.semanticWorking
            MemoryCategoryView.PITFALL -> colors.semanticNeedsDecision
            MemoryCategoryView.PREFERENCE -> colors.inkSecondary
        }

    Surface(
        shape = RoundedCornerShape(12.dp),
        color = colors.surface,
        modifier =
            Modifier.fillMaxWidth()
                .border(1.dp, colors.hairline, RoundedCornerShape(12.dp))
                .animateContentSize(
                    animationSpec = if (reducedMotion) snap() else GesangMotion.settleSizeSpring
                )
                .clickable { expanded = !expanded },
    ) {
        Column(modifier = Modifier.padding(14.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier =
                        Modifier.size(7.dp).background(categoryColor, CircleShape)
                )
                Spacer(Modifier.width(6.dp))
                Text(
                    text = "${record.category.name.lowercase()} / ${record.scope}",
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.inkSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    text = "r${record.revision}",
                    style = GesangMonoStyle,
                    color = colors.inkTertiary,
                )
            }
            Spacer(Modifier.height(6.dp))
            Text(
                text = record.title,
                style = MaterialTheme.typography.titleSmall,
                color = colors.inkPrimary,
                maxLines = if (expanded) 4 else 2,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(4.dp))
            if (expanded) {
                SelectionContainer {
                    Text(
                        text = record.body,
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.inkSecondary,
                    )
                }
                Spacer(Modifier.height(10.dp))
                HorizontalDivider(color = colors.hairline, thickness = 1.dp)
                Spacer(Modifier.height(6.dp))
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    val ts = record.validAtMs ?: record.approvedAtMs ?: record.createdAtMs
                    Text(
                        text =
                            DateUtils.getRelativeTimeSpanString(
                                ts,
                                System.currentTimeMillis(),
                                DateUtils.MINUTE_IN_MILLIS,
                            ).toString(),
                        style = GesangMonoStyle,
                        color = colors.inkTertiary,
                    )
                    Spacer(Modifier.weight(1f))
                    if (confirmRevoke) {
                        val cancelLabel = stringResource(R.string.cancel_action)
                        val confirmRevokeLabel = stringResource(R.string.memory_confirm_revoke)
                        TextButton(
                            onClick = { confirmRevoke = false },
                            modifier =
                                Modifier.heightIn(min = 48.dp).semantics {
                                    contentDescription = "$cancelLabel: ${record.title}"
                                },
                        ) {
                            Text(
                                text = cancelLabel,
                                style = MaterialTheme.typography.labelMedium,
                                color = colors.inkSecondary,
                            )
                        }
                        TextButton(
                            onClick = {
                                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                confirmRevoke = false
                                onRevoke()
                            },
                            enabled = !revoking,
                            modifier =
                                Modifier.heightIn(min = 48.dp).semantics {
                                    contentDescription = "$confirmRevokeLabel: ${record.title}"
                                },
                        ) {
                            Text(
                                text = confirmRevokeLabel,
                                style = MaterialTheme.typography.labelMedium,
                                color = colors.semanticDanger,
                            )
                        }
                    } else {
                        val revokeLabel = stringResource(R.string.memory_revoke_action)
                        TextButton(
                            onClick = { confirmRevoke = true },
                            enabled = !revoking,
                            modifier =
                                Modifier.heightIn(min = 48.dp).semantics {
                                    contentDescription = "$revokeLabel: ${record.title}"
                                },
                        ) {
                            Text(
                                text = revokeLabel,
                                style = MaterialTheme.typography.labelMedium,
                                color = colors.semanticDanger,
                            )
                        }
                    }
                }
            } else {
                Text(
                    text = record.body,
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.inkSecondary,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
private fun LineageSegment(
    docs: List<LineageDocView>,
    loading: Boolean,
    reducedMotion: Boolean,
) {
    val colors = LocalGesangColors.current
    val depths =
        remember(docs) {
            val byId = docs.associateBy { it.docId }
            val result = mutableMapOf<String, Int>()
            docs.forEach { doc ->
                var d = 0
                var cursor = doc.parentDocId
                val seen = mutableSetOf(doc.docId)
                while (cursor != null && seen.add(cursor) && d < 4) {
                    d += 1
                    cursor = byId[cursor]?.parentDocId
                }
                result[doc.docId] = d
            }
            result
        }

    if (loading && docs.isEmpty()) {
        Box(
            modifier = Modifier.fillMaxWidth().padding(32.dp),
            contentAlignment = Alignment.Center,
        ) {
            CircularProgressIndicator(
                modifier = Modifier.size(22.dp),
                strokeWidth = 2.dp,
                color = colors.accent,
            )
        }
    } else if (docs.isEmpty()) {
        CalmEmptyState(
            title = stringResource(R.string.lineage_empty_title),
            body = stringResource(R.string.lineage_empty_body),
        )
    } else {
        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(horizontal = 20.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            items(docs, key = { it.docId }) { doc ->
                LineageDocCard(
                    doc = doc,
                    depth = depths[doc.docId] ?: 0,
                    reducedMotion = reducedMotion,
                )
            }
        }
    }
}

@Composable
private fun LineageDocCard(
    doc: LineageDocView,
    depth: Int,
    reducedMotion: Boolean,
) {
    val colors = LocalGesangColors.current
    var expanded by remember(doc.docId) { mutableStateOf(false) }
    val kindLabel =
        when (doc.kind) {
            LineageDocKindView.IDEA -> "idea"
            LineageDocKindView.SPEC -> "spec"
            LineageDocKindView.PLAN -> "plan"
            LineageDocKindView.PR -> "pr"
        }

    Row(
        modifier = Modifier.fillMaxWidth().padding(start = (depth * 16).dp),
        verticalAlignment = Alignment.Top,
    ) {
        if (depth > 0) {
            Box(
                modifier =
                    Modifier.padding(top = 8.dp, end = 8.dp)
                        .width(1.dp)
                        .height(36.dp)
                        .background(colors.hairline)
            )
        }
        Surface(
            shape = RoundedCornerShape(12.dp),
            color = colors.surface,
            modifier =
                Modifier.weight(1f)
                    .border(1.dp, colors.hairline, RoundedCornerShape(12.dp))
                    .animateContentSize(
                        animationSpec =
                            if (reducedMotion) snap() else GesangMotion.settleSizeSpring
                    )
                    .clickable { expanded = !expanded },
        ) {
            Column(modifier = Modifier.padding(14.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(
                        modifier =
                            Modifier.background(colors.surfaceSubtle, RoundedCornerShape(4.dp))
                                .padding(horizontal = 6.dp, vertical = 2.dp)
                    ) {
                        Text(
                            text = kindLabel,
                            style = GesangMonoStyle,
                            color = colors.inkSecondary,
                        )
                    }
                    Spacer(Modifier.width(8.dp))
                    val revText =
                        doc.parentPinnedRevision?.let { "r${doc.revision} <- r$it" }
                            ?: "r${doc.revision}"
                    Text(
                        text = revText,
                        style = GesangMonoStyle,
                        color = colors.inkTertiary,
                    )
                    Spacer(Modifier.weight(1f))
                    when {
                        doc.drifted -> {
                            Box(
                                modifier =
                                    Modifier.background(
                                            colors.semanticNeedsDecisionBg,
                                            RoundedCornerShape(4.dp),
                                        )
                                        .padding(horizontal = 6.dp, vertical = 2.dp)
                            ) {
                                Text(
                                    text = stringResource(R.string.lineage_status_drifted),
                                    style = MaterialTheme.typography.labelSmall,
                                    color = colors.semanticNeedsDecisionInk,
                                )
                            }
                        }
                        doc.status == LineageDocStatusView.FROZEN -> {
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Box(
                                    modifier =
                                        Modifier.size(6.dp)
                                            .background(colors.semanticDone, CircleShape)
                                )
                                Spacer(Modifier.width(5.dp))
                                Text(
                                    text = stringResource(R.string.lineage_status_frozen),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = colors.inkSecondary,
                                )
                            }
                        }
                        else -> {
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Box(
                                    modifier =
                                        Modifier.size(6.dp)
                                            .background(colors.inkTertiary, CircleShape)
                                )
                                Spacer(Modifier.width(5.dp))
                                Text(
                                    text = stringResource(R.string.lineage_status_draft),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = colors.inkSecondary,
                                )
                            }
                        }
                    }
                }
                Spacer(Modifier.height(6.dp))
                Text(
                    text = doc.title,
                    style = MaterialTheme.typography.titleSmall,
                    color = colors.inkPrimary,
                    maxLines = if (expanded) 4 else 2,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = doc.slug,
                    style = GesangMonoStyle,
                    color = colors.inkTertiary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (expanded) {
                    Spacer(Modifier.height(8.dp))
                    if (doc.drifted && doc.driftReasons.isNotEmpty()) {
                        Column(
                            modifier =
                                Modifier.fillMaxWidth()
                                    .background(
                                        colors.semanticNeedsDecisionBg,
                                        RoundedCornerShape(8.dp),
                                    )
                                    .padding(10.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            doc.driftReasons.forEach { reason ->
                                Text(
                                    text = reason,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = colors.semanticNeedsDecisionInk,
                                )
                            }
                        }
                        Spacer(Modifier.height(8.dp))
                    }
                    Text(
                        text = "sha256: ${doc.contentSha256.take(8)}",
                        style = GesangMonoStyle,
                        color = colors.inkTertiary,
                    )
                    Spacer(Modifier.height(6.dp))
                    SelectionContainer {
                        Text(
                            text = doc.bodyMarkdown,
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.inkSecondary,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun CalmEmptyState(title: String, body: String) {
    val colors = LocalGesangColors.current
    Column(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 32.dp, vertical = 48.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            text = title,
            style = MaterialTheme.typography.titleSmall,
            color = colors.inkPrimary,
        )
        Spacer(Modifier.height(6.dp))
        Text(
            text = body,
            style = MaterialTheme.typography.bodySmall,
            color = colors.inkSecondary,
        )
    }
}
