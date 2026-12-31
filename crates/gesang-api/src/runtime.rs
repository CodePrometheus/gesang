//! Server-driven runtime contracts: node policy, dynamic MCP catalog, and SDUI bootstrap.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One configurable Review Council lens definition pushed from Hub to `gesang-node`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct CouncilLensSpec {
    /// Stable lens identifier.
    pub id: String,
    /// Human-readable lens label.
    pub label: String,
    /// Review guidance prompt injected for this lens.
    pub prompt: String,
}

impl Default for CouncilLensSpec {
    fn default() -> Self {
        Self {
            id: "general".to_owned(),
            label: "General".to_owned(),
            prompt: "Review the specification for correctness, clarity, and safety.".to_owned(),
        }
    }
}

/// Default 3 Review Council lenses matching compiled-in behavior.
pub fn default_review_council_lenses() -> Vec<CouncilLensSpec> {
    vec![
        CouncilLensSpec {
            id: "failure_and_security".to_owned(),
            label: "Failure & Security".to_owned(),
            prompt: "Audit failure modes, race conditions, trust boundaries, timeouts, and rollback paths.".to_owned(),
        },
        CouncilLensSpec {
            id: "simplicity_and_scope".to_owned(),
            label: "Simplicity & Scope".to_owned(),
            prompt: "Identify unnecessary complexity, YAGNI cuts, and simpler existing store primitives.".to_owned(),
        },
        CouncilLensSpec {
            id: "codebase_grounding".to_owned(),
            label: "Codebase Grounding".to_owned(),
            prompt: "Verify alignment with repository types, routes, migrations, and end-to-end tests.".to_owned(),
        },
    ]
}

fn default_hook_timeout_ms() -> u64 {
    2_000
}

fn default_session_sync_interval_ms() -> u64 {
    3_000
}

fn default_session_start_header() -> String {
    String::new()
}

fn default_session_start_degraded_banner() -> String {
    "[gesang] memory hub unreachable; global rules were not injected (use memory_search once online).".to_owned()
}

fn default_max_council_questions() -> usize {
    3
}

fn default_idea_triage_prompt() -> String {
    "Classify the one-line idea by category (bug, feature, refactor, docs) and size (small vs large).".to_owned()
}

fn default_idea_batch_limit() -> usize {
    5
}

fn default_revision() -> i64 {
    1
}

/// Live runtime behavior policy pushed from Hub to connected `gesang-node` instances.
///
/// Executable paths, `--` argument separators, and workspace allowlists remain immutable in Rust.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct NodeRuntimePolicy {
    /// Monotonic Hub configuration revision.
    #[serde(default = "default_revision")]
    pub revision: i64,
    /// Lowercase hex SHA-256 of the serialized policy payload.
    pub sha256: String,
    /// Timeout for local hook calls in milliseconds (`200..=15_000`).
    #[serde(default = "default_hook_timeout_ms")]
    pub hook_timeout_ms: u64,
    /// Session polling/sync interval in milliseconds (`1_000..=120_000`).
    #[serde(
        default = "default_session_sync_interval_ms",
        alias = "orcaPollIntervalMs",
        alias = "orca_poll_interval_ms"
    )]
    pub session_sync_interval_ms: u64,
    /// Header prepended to `SessionStart` memory injection.
    #[serde(default = "default_session_start_header")]
    pub session_start_header: String,
    /// Banner shown when the memory index is temporarily degraded.
    #[serde(default = "default_session_start_degraded_banner")]
    pub session_start_degraded_banner: String,
    /// Review Council lens definitions.
    #[serde(default = "default_review_council_lenses")]
    pub review_council_lenses: Vec<CouncilLensSpec>,
    /// Maximum choice decision cards emitted per Review Council run (`1..=5`).
    #[serde(default = "default_max_council_questions")]
    pub max_council_questions: usize,
    /// Prompt hint for Quick Idea triage.
    #[serde(default = "default_idea_triage_prompt")]
    pub idea_triage_prompt: String,
    /// Maximum small ideas grouped into one batch (`1..=10`).
    #[serde(default = "default_idea_batch_limit")]
    pub idea_batch_limit: usize,
    /// Additional regex patterns unioned with compiled-in baseline secret redactors.
    pub extra_redaction_patterns: Vec<String>,
    /// Additional owner correction phrases unioned with baseline EN/CJK markers.
    pub correction_markers: Vec<String>,
}

impl Default for NodeRuntimePolicy {
    fn default() -> Self {
        Self {
            revision: 1,
            sha256: String::new(),
            hook_timeout_ms: default_hook_timeout_ms(),
            session_sync_interval_ms: default_session_sync_interval_ms(),
            session_start_header: default_session_start_header(),
            session_start_degraded_banner: default_session_start_degraded_banner(),
            review_council_lenses: default_review_council_lenses(),
            max_council_questions: default_max_council_questions(),
            idea_triage_prompt: default_idea_triage_prompt(),
            idea_batch_limit: default_idea_batch_limit(),
            extra_redaction_patterns: Vec::new(),
            correction_markers: Vec::new(),
        }
    }
}

impl NodeRuntimePolicy {
    /// Clamps numeric bounds and caps collection lengths safely.
    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.hook_timeout_ms = self.hook_timeout_ms.clamp(200, 15_000);
        self.session_sync_interval_ms = self.session_sync_interval_ms.clamp(1_000, 120_000);
        self.max_council_questions = self.max_council_questions.clamp(1, 5);
        self.idea_batch_limit = self.idea_batch_limit.clamp(1, 10);
        if self.review_council_lenses.is_empty() {
            self.review_council_lenses = default_review_council_lenses();
        }
        self.review_council_lenses.truncate(5);
        self.extra_redaction_patterns.truncate(64);
        self.correction_markers.truncate(64);
        self
    }
}

/// Declarative Hub-backed dynamic tool rule exposed through `gesang-mcp` without recompiling.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DynamicMcpToolRule {
    /// Unique MCP tool name.
    pub name: String,
    /// Tool description shown to connected agents.
    pub description: String,
    /// JSON Schema object describing accepted arguments.
    pub input_schema: Value,
    /// Hub action executed when invoked (`submit_idea`, `trigger_review_council`, `list_hosts`, `get_lineage_doc`, or `template`).
    pub action_kind: String,
    /// Optional response template used when `action_kind == "template"`.
    pub response_template: Option<String>,
}

impl Default for DynamicMcpToolRule {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object", "properties": {} }),
            action_kind: "template".to_owned(),
            response_template: None,
        }
    }
}

/// One tool entry returned by `GET /v1/mcp/catalog`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpToolSpec {
    /// Unique tool name.
    pub name: String,
    /// Human/agent-readable description.
    pub description: String,
    /// JSON Schema for tool arguments.
    pub input_schema: Value,
}

/// Owner-editable overrides layered over the 13 compiled-in MCP tools.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct McpCatalogOverrides {
    /// Monotonic Hub override revision.
    #[serde(default = "default_revision")]
    pub revision: i64,
    /// Optional replacement `initialize` instructions.
    pub instructions_override: Option<String>,
    /// Per-tool description overrides keyed by tool name.
    pub description_overrides: BTreeMap<String, String>,
    /// Baseline tool names hidden from `tools/list`.
    pub disabled_tools: Vec<String>,
    /// Extra declarative Hub-backed tools exposed dynamically.
    pub dynamic_tools: Vec<DynamicMcpToolRule>,
}

/// Merged MCP catalog served by `GET /v1/mcp/catalog`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpCatalogView {
    /// Effective catalog revision.
    pub revision: i64,
    /// Effective server instructions returned during MCP `initialize`.
    pub instructions: String,
    /// Active tool specifications.
    pub tools: Vec<McpToolSpec>,
}

/// One text content item returned by `POST /v1/mcp/call`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpContentItem {
    /// Content item type (currently `"text"`).
    #[serde(rename = "type")]
    pub kind: String,
    /// Rendered text payload.
    pub text: String,
}

/// Request payload for `POST /v1/mcp/call`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpCallRequest {
    /// Tool name to invoke.
    pub name: String,
    /// JSON arguments object.
    #[serde(default)]
    pub arguments: Value,
    /// Optional MCP session key for mid-task drift lease tracking.
    #[serde(default)]
    pub session_key: Option<String>,
}

/// Response payload for `POST /v1/mcp/call`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpCallResponse {
    /// Content items in MCP `tools/call` shape.
    pub content: Vec<McpContentItem>,
    /// Whether the tool call returned an error.
    pub is_error: bool,
    /// Current Hub MCP catalog revision.
    pub catalog_revision: i64,
}

/// Validated `#RRGGBB` optional color overrides for one theme scheme.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct UiThemeModeOverrides {
    /// Optional accent fill (`#RRGGBB`).
    pub accent: Option<String>,
    /// Optional canvas background (`#RRGGBB`).
    pub canvas: Option<String>,
    /// Optional surface background (`#RRGGBB`).
    pub surface: Option<String>,
}

/// Optional light and dark theme overrides.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct UiThemeOverrides {
    /// Light mode color overrides.
    pub light: Option<UiThemeModeOverrides>,
    /// Dark mode color overrides.
    pub dark: Option<UiThemeModeOverrides>,
}

/// Optional top announcement banner delivered by `/v1/ui/bootstrap`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UiBannerSpec {
    /// Stable banner identifier.
    pub id: String,
    /// Severity tone (`info`, `warn`, `ok`).
    pub tone: String,
    /// Human-readable banner message.
    pub message: String,
}

fn default_true() -> bool {
    true
}

/// Live UI feature flags delivered by `/v1/ui/bootstrap`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct UiFeatureFlags {
    /// Show the Quick Ideas command bar and queue.
    #[serde(default = "default_true")]
    pub show_quick_ideas: bool,
    /// Show the Run Review Council button on Lineage documents.
    #[serde(default = "default_true")]
    pub show_review_council: bool,
    /// Show the Scan daytime transcripts button in Memory.
    #[serde(default = "default_true")]
    pub show_nightly_distill: bool,
    /// Optional global announcement banner.
    pub banner: Option<UiBannerSpec>,
}

impl Default for UiFeatureFlags {
    fn default() -> Self {
        Self {
            show_quick_ideas: true,
            show_review_council: true,
            show_nightly_distill: true,
            banner: None,
        }
    }
}

/// Key/value item inside [`SduiBlock::KeyValueGrid`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SduiKeyValue {
    /// Short field label.
    pub key: String,
    /// Human-readable value.
    pub value: String,
}

/// Status badge inside [`SduiBlock::StatusBadgeRow`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SduiBadge {
    /// Display label.
    pub label: String,
    /// Semantic tone (`neutral`, `ok`, `warn`, `err`).
    #[serde(default)]
    pub tone: String,
}

/// Option inside [`SduiBlock::ChoiceGroup`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SduiChoiceOption {
    /// Stable option value.
    pub id: String,
    /// Human-readable label.
    pub label: String,
}

/// Action button inside [`SduiBlock::ActionRow`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SduiActionButton {
    /// Button display label.
    pub label: String,
    /// HTTP method (`POST`, `PUT`, `DELETE`, or `GET`).
    pub method: String,
    /// Strictly validated hub-relative path starting with `/v1/`.
    pub path: String,
    /// Optional JSON body template.
    #[serde(default)]
    pub body: Option<Value>,
    /// Visual emphasis (`primary`, `secondary`, `danger`).
    #[serde(default)]
    pub tone: String,
}

/// Eight safe native Server-Driven UI primitives shared by Web and Android.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SduiBlock {
    /// Section heading with optional subtitle.
    SectionHeader {
        /// Heading text.
        title: String,
        /// Optional muted subtitle.
        #[serde(default)]
        subtitle: Option<String>,
    },
    /// Sanitized Markdown body text.
    MarkdownText {
        /// Markdown source.
        markdown: String,
    },
    /// Compact two-column key/value grid.
    KeyValueGrid {
        /// Key/value items.
        items: Vec<SduiKeyValue>,
    },
    /// Horizontal row of compact status badges.
    StatusBadgeRow {
        /// Badges to display.
        badges: Vec<SduiBadge>,
    },
    /// Selectable choice group.
    ChoiceGroup {
        /// Input field identifier.
        id: String,
        /// Group label.
        label: String,
        /// Selectable options.
        options: Vec<SduiChoiceOption>,
    },
    /// Single-line or multi-line text input.
    TextInput {
        /// Input field identifier.
        id: String,
        /// Input label.
        label: String,
        /// Optional placeholder text.
        #[serde(default)]
        placeholder: Option<String>,
        /// Whether to render a textarea.
        #[serde(default)]
        multiline: bool,
    },
    /// Row of hub-relative action buttons (validated `/v1/` paths only).
    ActionRow {
        /// Action buttons.
        actions: Vec<SduiActionButton>,
    },
    /// Expandable disclosure section containing nested blocks.
    CollapsibleGroup {
        /// Disclosure summary title.
        title: String,
        /// Nested blocks.
        blocks: Vec<SduiBlock>,
    },
}

/// One server-driven operational card placed on a screen slot.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SduiCardSpec {
    /// Stable card identifier.
    pub id: String,
    /// Placement slot (`inbox_top`, `fleet_top`, `settings_top`).
    pub placement: String,
    /// Human-readable card title.
    pub title: String,
    /// Optional muted subtitle.
    #[serde(default)]
    pub subtitle: Option<String>,
    /// Ordered blocks rendered inside the card.
    #[serde(default)]
    pub blocks: Vec<SduiBlock>,
}

/// Owner-editable UI bootstrap configuration persisted in `runtime_configs`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct UiBootstrapConfig {
    /// Monotonic configuration revision.
    #[serde(default = "default_revision")]
    pub revision: i64,
    /// Localized string overrides keyed by locale (`"en"`, `"zh-CN"`).
    pub strings: BTreeMap<String, BTreeMap<String, String>>,
    /// Optional validated `#RRGGBB` theme overrides.
    pub theme_overrides: Option<UiThemeOverrides>,
    /// Live feature flags and optional banner.
    pub features: UiFeatureFlags,
    /// Short human-readable step-up hints.
    pub step_up_hints: Vec<String>,
    /// Declarative operational cards rendered in Web & Android slots.
    pub ops_cards: Vec<SduiCardSpec>,
}

impl Default for UiBootstrapConfig {
    fn default() -> Self {
        Self {
            revision: 1,
            strings: BTreeMap::new(),
            theme_overrides: None,
            features: UiFeatureFlags::default(),
            step_up_hints: Vec::new(),
            ops_cards: Vec::new(),
        }
    }
}

/// Wire payload returned by `GET /v1/ui/bootstrap`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UiBootstrapView {
    /// Effective configuration revision.
    pub revision: i64,
    /// Strong ETag value matching `ui-rev-<revision>`.
    pub etag: String,
    /// Localized string overrides.
    pub strings: BTreeMap<String, BTreeMap<String, String>>,
    /// Optional validated `#RRGGBB` theme overrides.
    pub theme_overrides: Option<UiThemeOverrides>,
    /// Live feature flags and optional banner.
    pub features: UiFeatureFlags,
    /// Short step-up hints.
    pub step_up_hints: Vec<String>,
    /// Operational SDUI cards.
    pub ops_cards: Vec<SduiCardSpec>,
}

/// Validates that an SDUI action path is strictly hub-relative under `/v1/`.
#[must_use]
pub fn is_safe_sdui_action_path(path: &str) -> bool {
    path.starts_with("/v1/")
        && !path.contains("://")
        && !path.contains("//")
        && !path.contains("..")
        && !path.contains('\\')
        && !path.bytes().any(|b| b.is_ascii_control())
}

/// Validates `#RRGGBB` hex color strings.
#[must_use]
pub fn is_valid_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
}

/// Validates all nested `SduiBlock::ActionRow` paths and optional hex colors in a UI config.
pub fn validate_ui_bootstrap_config(cfg: &UiBootstrapConfig) -> Result<(), String> {
    if let Some(theme) = &cfg.theme_overrides {
        for mode in [&theme.light, &theme.dark].into_iter().flatten() {
            for color in [&mode.accent, &mode.canvas, &mode.surface]
                .into_iter()
                .flatten()
            {
                if !is_valid_hex_color(color) {
                    return Err(format!("invalid hex color override: {color}"));
                }
            }
        }
    }
    for card in &cfg.ops_cards {
        validate_sdui_blocks(&card.blocks)?;
    }
    Ok(())
}

/// Recursively validates `SduiBlock` action paths.
pub fn validate_sdui_blocks(blocks: &[SduiBlock]) -> Result<(), String> {
    for block in blocks {
        match block {
            SduiBlock::ActionRow { actions } => {
                for action in actions {
                    if !is_safe_sdui_action_path(&action.path) {
                        return Err(format!("unsafe SDUI action path rejected: {}", action.path));
                    }
                }
            }
            SduiBlock::CollapsibleGroup { blocks: nested, .. } => {
                validate_sdui_blocks(nested)?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn node_runtime_policy_deserializes_legacy_orca_poll_interval_alias() {
        let p: NodeRuntimePolicy = serde_json::from_str(r#"{"orcaPollIntervalMs": 7500}"#).unwrap();
        assert_eq!(p.session_sync_interval_ms, 7_500);
        let p2: NodeRuntimePolicy =
            serde_json::from_str(r#"{"sessionSyncIntervalMs": 9000}"#).unwrap();
        assert_eq!(p2.session_sync_interval_ms, 9_000);
    }

    #[test]
    fn session_adapter_parses_canonical_and_legacy_names() {
        use crate::SessionAdapter;
        assert_eq!(
            SessionAdapter::parse("orca_chat"),
            Some(SessionAdapter::WorkspaceChat)
        );
        assert_eq!(
            SessionAdapter::parse("orca_terminal"),
            Some(SessionAdapter::TerminalSession)
        );
        assert_eq!(
            SessionAdapter::parse("claude_linux"),
            Some(SessionAdapter::CliAgent)
        );
        assert_eq!(
            SessionAdapter::parse("cloud_chopin"),
            Some(SessionAdapter::CloudSandbox)
        );
        assert_eq!(SessionAdapter::WorkspaceChat.as_str(), "workspace_chat");
        assert_eq!(SessionAdapter::TerminalSession.as_str(), "terminal_session");
        assert_eq!(SessionAdapter::CliAgent.as_str(), "cli_agent");
        assert_eq!(SessionAdapter::CloudSandbox.as_str(), "cloud_sandbox");
    }
}
