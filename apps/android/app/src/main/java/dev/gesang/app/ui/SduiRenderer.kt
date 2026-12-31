package dev.gesang.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import dev.gesang.app.ui.theme.LocalGesangColors
import org.json.JSONArray
import org.json.JSONObject

/**
 * Parses optional global banner message and placement-filtered operational cards from
 * `/v1/ui/bootstrap` JSON.
 */
fun parseSduiBannerAndCards(
    bootstrapJson: String?,
    placement: String,
): Pair<String?, List<JSONObject>> {
    if (bootstrapJson.isNullOrBlank()) return null to emptyList()
    return runCatching {
            val root = JSONObject(bootstrapJson)
            val banner =
                root
                    .optJSONObject("features")
                    ?.optJSONObject("banner")
                    ?.optString("message", "")
                    ?.takeIf { it.isNotBlank() }
            val arr = root.optJSONArray("opsCards") ?: JSONArray()
            val cards = mutableListOf<JSONObject>()
            for (i in 0 until arr.length()) {
                val card = arr.optJSONObject(i) ?: continue
                val cardPlacement = card.optString("placement", "")
                if (cardPlacement == placement || cardPlacement == "global") {
                    cards.add(card)
                }
            }
            banner to cards
        }
        .getOrElse { null to emptyList() }
}

/**
 * Pure-Compose renderer for server-driven UI (`SDUI`) cards fetched from `/v1/ui/bootstrap`.
 * Supports strictly the 8 canonical safe primitives without dynamic code execution or WebViews.
 */
@Composable
fun SduiCardView(
    cardJson: JSONObject,
    onAction: (method: String, path: String, bodyJson: String?) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = LocalGesangColors.current
    val title = cardJson.optString("title", "")
    val subtitle = cardJson.optString("subtitle", "").takeIf { it.isNotBlank() }
    val blocks = cardJson.optJSONArray("blocks") ?: JSONArray()
    val formValues = remember(cardJson.optString("id")) { mutableStateMapOf<String, String>() }

    Surface(
        modifier = modifier.fillMaxWidth().semantics { contentDescription = title },
        color = colors.surface,
        shape = RoundedCornerShape(10.dp),
        border = BorderStroke(1.dp, colors.borderHairline),
    ) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (title.isNotBlank()) {
                Text(
                    text = title,
                    style = MaterialTheme.typography.titleMedium,
                    color = colors.inkPrimary,
                )
            }
            if (subtitle != null) {
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.inkSecondary,
                )
            }
            SduiBlockList(blocks = blocks, formValues = formValues, onAction = onAction)
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SduiBlockList(
    blocks: JSONArray,
    formValues: MutableMap<String, String>,
    onAction: (method: String, path: String, bodyJson: String?) -> Unit,
) {
    val colors = LocalGesangColors.current
    for (i in 0 until blocks.length()) {
        val block = blocks.optJSONObject(i) ?: continue
        when (block.optString("kind")) {
            "section_header" -> {
                Text(
                    text = block.optString("title", ""),
                    style = MaterialTheme.typography.titleSmall,
                    color = colors.inkPrimary,
                )
                block.optString("subtitle", "").takeIf { it.isNotBlank() }?.let { sub ->
                    Text(
                        text = sub,
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.inkSecondary,
                    )
                }
            }
            "markdown_text" -> {
                Text(
                    text = block.optString("markdown", ""),
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.inkPrimary,
                )
            }
            "key_value_grid" -> {
                val items = block.optJSONArray("items") ?: JSONArray()
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    for (j in 0 until items.length()) {
                        val item = items.optJSONObject(j) ?: continue
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = item.optString("key", ""),
                                style = MaterialTheme.typography.labelMedium,
                                color = colors.inkSecondary,
                            )
                            Text(
                                text = item.optString("value", ""),
                                style = MaterialTheme.typography.bodyMedium,
                                color = colors.inkPrimary,
                            )
                        }
                    }
                }
            }
            "status_badge_row" -> {
                val badges = block.optJSONArray("badges") ?: JSONArray()
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (j in 0 until badges.length()) {
                        val badge = badges.optJSONObject(j) ?: continue
                        Text(
                            text = badge.optString("label", ""),
                            style = MaterialTheme.typography.labelMedium,
                            color = colors.inkPrimary,
                        )
                    }
                }
            }
            "text_input" -> {
                val id = block.optString("id", "")
                val label = block.optString("label", id)
                val placeholder = block.optString("placeholder", "")
                val multiline = block.optBoolean("multiline", false)
                OutlinedTextField(
                    value = formValues[id] ?: "",
                    onValueChange = { formValues[id] = it },
                    label = { Text(label) },
                    placeholder = if (placeholder.isNotBlank()) ({ Text(placeholder) }) else null,
                    singleLine = !multiline,
                    modifier =
                        Modifier.fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .semantics { contentDescription = label },
                )
            }
            "choice_group" -> {
                val id = block.optString("id", "")
                val label = block.optString("label", id)
                val options = block.optJSONArray("options") ?: JSONArray()
                Text(
                    text = label,
                    style = MaterialTheme.typography.labelMedium,
                    color = colors.inkSecondary,
                )
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (j in 0 until options.length()) {
                        val opt = options.optJSONObject(j) ?: continue
                        val optId = opt.optString("id", "")
                        val optLabel = opt.optString("label", optId)
                        FilterChip(
                            selected = formValues[id] == optId,
                            onClick = { formValues[id] = optId },
                            label = { Text(optLabel) },
                            modifier =
                                Modifier.heightIn(min = 48.dp).semantics {
                                    contentDescription = optLabel
                                },
                        )
                    }
                }
            }
            "action_row" -> {
                val actions = block.optJSONArray("actions") ?: JSONArray()
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (j in 0 until actions.length()) {
                        val act = actions.optJSONObject(j) ?: continue
                        val label = act.optString("label", "Run")
                        val method = act.optString("method", "POST")
                        val path = act.optString("path", "")
                        OutlinedButton(
                            onClick = {
                                val body =
                                    buildMergedActionBody(
                                        act.optJSONObject("body"),
                                        formValues,
                                        method,
                                    )
                                onAction(method, path, body)
                            },
                            modifier =
                                Modifier.heightIn(min = 48.dp).semantics {
                                    contentDescription = label
                                },
                        ) {
                            Text(label)
                        }
                    }
                }
            }
            "collapsible_group" -> {
                val groupTitle = block.optString("title", "Details")
                val nested = block.optJSONArray("blocks") ?: JSONArray()
                var expanded by remember(groupTitle) { mutableStateOf(false) }
                TextButton(
                    onClick = { expanded = !expanded },
                    modifier =
                        Modifier.heightIn(min = 48.dp).semantics {
                            contentDescription = groupTitle
                        },
                ) {
                    Text(if (expanded) "Hide $groupTitle" else "Show $groupTitle")
                }
                if (expanded) {
                    SduiBlockList(blocks = nested, formValues = formValues, onAction = onAction)
                }
            }
        }
    }
}

private fun buildMergedActionBody(
    baseBody: JSONObject?,
    formValues: Map<String, String>,
    method: String,
): String? {
    if (method.equals("GET", ignoreCase = true)) return null
    val merged = if (baseBody != null) JSONObject(baseBody.toString()) else JSONObject()
    for ((k, v) in formValues) {
        merged.put(k, v)
    }
    return merged.toString()
}
