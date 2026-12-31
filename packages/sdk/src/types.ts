/**
 * Platform and execution contract types aligned with `gesang-host` OpenAPI 3.1.0.
 */

export type PermissionMode = "full_access" | "scoped" | "ask";

export type GrantPurpose = "task" | "improvement";

export type DeliveryState = "pending" | "accepted" | "rejected";

export type AgentEventKind = "snapshot" | "update" | "resync_required";

export type GoalStatus =
  | "accepted"
  | "running"
  | "waiting_user"
  | "waiting_authorization"
  | "waiting_time"
  | "waiting_dependency"
  | "stopping"
  | "completed"
  | "stopped"
  | "failed";

export type ConversationMode = "read" | "full";

export type ModelCredentialKind = "api_key" | "oauth";

export type WebhookIngestStatus = "accepted" | "filtered" | "disabled";

export interface Agent {
  id: string;
  ownerId: string;
  engine: string;
  createdAt: string;
}

export interface CapabilityScope {
  capability: string;
  resource: string;
}

export interface Grant {
  id: string;
  agentId: string;
  purpose: GrantPurpose;
  version: number;
  mode: PermissionMode;
  scopes: CapabilityScope[];
  revokedAt: string | null;
}

export interface GrantSelection {
  mode: PermissionMode;
  scopes: CapabilityScope[];
}

export interface SessionSnapshot {
  ownerId: string;
  agent: Agent;
  grant: Grant | null;
}

export interface ServerConfiguration {
  apiVersion: number;
  issuer: string;
  authorizationEndpoint: string;
  tokenEndpoint: string;
  clientId: string;
  redirectUri: string;
  scopes: string[];
}

export interface ApiProblem {
  code: string;
  message: string;
}

export type CommandAuthorization =
  | { kind: "owner" }
  | { kind: "grant"; id: string; version: number };

export interface GoalGrant {
  id: string;
  version: number;
}

export interface GoalContinuation {
  goalId: string;
  expectedVersion: number;
}

export type GoalCommand =
  | {
      kind: "goal.submit";
      objective: string;
      completionCriteria: string[];
      grant: GoalGrant;
      continuation?: GoalContinuation;
    }
  | {
      kind: "goal.input";
      goalId: string;
      expectedVersion: number;
      text: string;
      questionId?: string;
      grant?: GoalGrant;
    }
  | {
      kind: "goal.stop";
      goalId: string;
      expectedVersion: number;
    };

export interface CommandSubmission<C = GoalCommand> {
  requestId: string;
  authorization: CommandAuthorization;
  command: C;
}

export interface CommandReceipt {
  requestId: string;
  agentId: string;
  state: DeliveryState;
  engineReceipt: unknown | null;
  problem: ApiProblem | null;
}

export interface GoalWaiting {
  reason: string;
  questionId?: string;
  until?: number;
}

export interface GoalArtifact {
  path: string;
  sha256: string;
}

export type GoalEvidence =
  | {
      kind: "assistant";
      criterion: number;
      entryId: number;
    }
  | {
      kind: "tool";
      criterion: number;
      entryId: number;
      artifact?: GoalArtifact;
    };

export interface GoalResult {
  summary: string;
  evidence: GoalEvidence[];
  verifiedAt: number;
}

export interface GoalSnapshot {
  goalId: string;
  conversationId: number;
  version: number;
  objective: string;
  completionCriteria: string[];
  status: GoalStatus;
  grant: GoalGrant;
  createdAt: number;
  updatedAt: number;
  waiting?: GoalWaiting;
  result?: GoalResult;
}

export interface GoalPage {
  goals: GoalSnapshot[];
  cursor?: Record<string, unknown> | null;
}

export interface PublishedArtifact {
  artifactId: string;
  goalId: string;
  operationId: string;
  name: string;
  sha256: string;
  sizeBytes: number;
}

export interface GoalArtifactsResponse<T = PublishedArtifact> {
  artifacts: T[];
}

export interface ConversationRecord {
  id: number;
  [extra: string]: unknown;
}

export interface TranscriptEntry {
  id: number;
  conversationId: number;
  kind: string;
  model: unknown[] | null;
  data: unknown | null;
  [extra: string]: unknown;
}

export interface ConversationView {
  conversation: ConversationRecord;
  entries: TranscriptEntry[];
  before?: number;
  docs: Record<string, unknown>;
}

export interface ConversationState {
  view: ConversationView;
  mode: ConversationMode;
  name: string;
  submissions: Record<string, unknown>;
  running: unknown | null;
}

export interface AgentEvent {
  id: number;
  kind: AgentEventKind;
  goalId?: string;
  conversationId?: number;
  revision?: number;
  state?: unknown;
  changedPaths?: unknown;
  retiredMembers?: string[];
}

export interface ModelReference {
  provider: string;
  modelId: string;
}

export interface ModelChoice {
  provider: string;
  modelId: string;
  name: string;
  contextWindow: number;
  images: boolean;
  thinkingLevels: string[];
}

export interface ModelChoices {
  models: ModelChoice[];
  current: ModelReference | null;
}

export interface ModelCredentialInfo {
  provider: string;
  type: ModelCredentialKind;
}

export interface ModelLoginWay {
  type: ModelCredentialKind;
  name: string;
  subscription: boolean;
}

export interface ModelSettingsProvider {
  id: string;
  name: string;
  ways: ModelLoginWay[];
  hosts: string[];
}

export interface ModelSettingsSnapshot {
  providers: ModelSettingsProvider[];
  credentials: ModelCredentialInfo[];
  models: ModelChoice[];
  execution: ModelReference | null;
  review: ModelReference | null;
}

export type ModelSettingsUpdate =
  | {
      action: "set";
      provider: string;
      key: string;
    }
  | {
      action: "remove";
      provider: string;
    };

export interface LoopStanding {
  version: number;
  inUse: number;
  archived: number;
  kinds: number;
  recurring: number;
  shelved: number;
  corrections: number;
  held: number;
  spentUsd: number;
  weeklyBudgetUsd: number | null;
}

export interface LoopChange {
  id: string;
  added: string;
  kind: string;
  archived: boolean;
  text: string;
}

export interface CorrectionKind {
  key: string;
  sessions: number;
  examples: string[];
}

export interface HeldChange {
  id: string;
  failure: string;
  kind: string;
  skill: string | null;
  text: string;
  prediction: string;
  reasons: string[];
}

export interface LoopSettings {
  weeklyBudgetUsd: number | null;
  regularModel: string | null;
  strongModel: string | null;
  holdForReview: boolean;
}

export interface LoopSettingsPatch {
  weeklyBudgetUsd?: number | null;
  regularModel?: string | null;
  strongModel?: string | null;
  holdForReview?: boolean;
}

export interface RsiUndoRequest {
  id: string;
}

export interface RsiDecisionRequest {
  approve: boolean;
}

export interface RsiCorrectionAnswerRequest {
  learn: boolean;
}

export type ScheduleSpec =
  | {
      kind: "cron";
      expression: string;
    }
  | {
      kind: "everyMs";
      intervalMs: number;
    };

export interface Schedule {
  id: string;
  agentId: string;
  ownerId: string;
  name: string;
  spec: ScheduleSpec;
  authorization: CommandAuthorization;
  payload: unknown;
  enabled: boolean;
  nextFireAt: string;
  lastFiredAt: string | null;
  lastRequestId: string | null;
  fireCount: number;
  createdAt: string;
  updatedAt: string;
}

export interface ScheduleDefinition {
  name: string;
  spec: ScheduleSpec;
  authorization: CommandAuthorization;
  payload: unknown;
  enabled?: boolean;
}

export type JsonMatchCondition =
  | { op: "exists" }
  | { op: "equals"; value: unknown }
  | { op: "in"; values: unknown[] };

export interface JsonFieldRule {
  path: string;
  condition: JsonMatchCondition;
}

export interface WebhookFilter {
  headers?: Record<string, string>;
  jsonRules?: JsonFieldRule[];
}

export interface WebhookTrigger {
  id: string;
  agentId: string;
  ownerId: string;
  name: string;
  filter: WebhookFilter;
  authorization: CommandAuthorization;
  payload: unknown;
  enabled: boolean;
  createdAt: string;
  updatedAt: string;
}

export interface WebhookTriggerDefinition {
  name: string;
  secret: string;
  filter?: WebhookFilter;
  authorization: CommandAuthorization;
  payload: unknown;
  enabled?: boolean;
}

export interface WebhookIngestResponse {
  status: WebhookIngestStatus;
  deliveryId: string;
  receipt?: CommandReceipt;
}

// --- Multi-Host Nodes & Remote Sessions ---

export type NodeOs = "macos" | "linux";
export type NodeStatus = "online" | "offline";

export interface NodeRecord {
  nodeId: string;
  ownerId: string;
  name: string;
  os: NodeOs;
  status: NodeStatus;
  tags: string[];
  capabilities: string[];
  version: string;
  lastSeenAt?: string | null;
  createdAt: string;
  activeSessionCount: number;
  targetTriple?: string | null;
  upgradeStatus?: string | null;
}

export interface CreateNodeEnrollmentRequest {
  name: string;
  tags?: string[];
  ttlSecs?: number;
}

export interface NodeEnrollmentResponse {
  enrollmentId: string;
  enrollmentToken: string;
  name: string;
  tags: string[];
  expiresAt: string;
}

export type SessionAdapter =
  | "workspace_chat"
  | "terminal_session"
  | "cli_agent"
  | "cloud_sandbox";
export type RemoteSessionStatus = "working" | "needs_decision" | "idle" | "done" | "failed";

export interface RemoteSessionView {
  sessionId: string;
  nodeId: string;
  nodeName: string;
  adapter: SessionAdapter;
  runtime?: string | null;
  title: string;
  workspace: string;
  branch?: string | null;
  status: RemoteSessionStatus;
  lastMessagePreview?: string | null;
  pendingDecisionCount: number;
  updatedAt: string;
}

export interface RemoteSessionMessageView {
  id: string;
  role: string;
  text: string;
  createdAt?: string | null;
}

export interface SendRemoteMessageRequest {
  requestId: string;
  text: string;
}

export interface SpawnRemoteSessionRequest {
  requestId: string;
  adapter: SessionAdapter;
  runtime?: string | null;
  workspace: string;
  prompt: string;
  title?: string;
}

export interface NodeCommandAccepted {
  commandId: string;
  requestId: string;
  nodeId: string;
  sessionId?: string | null;
  status: string;
}

// --- Unified Decisions ---

export type DecisionKind = "tool_permission" | "choice" | "freeform" | "approval_freeze";
export type DecisionStatus = "pending" | "resolved" | "expired" | "superseded" | "canceled";
export type DecisionOptionStyle = "primary" | "secondary" | "destructive";

export interface DecisionOption {
  id: string;
  label: string;
  style: DecisionOptionStyle;
}

export interface DecisionSettlement {
  winner: string;
  optionId?: string | null;
  freeText?: string | null;
  approved?: boolean | null;
  reason?: string | null;
}

export interface DecisionCardView {
  decisionId: string;
  ownerId: string;
  nodeId: string;
  nodeName: string;
  sessionId: string;
  kind: DecisionKind;
  status: DecisionStatus;
  title: string;
  summary: string;
  detail: unknown;
  options: DecisionOption[];
  recommendedOptionId?: string | null;
  allowFreeText: boolean;
  expiresAt?: string | null;
  createdAt: string;
  resolvedAt?: string | null;
  resolution?: DecisionSettlement | null;
}

export interface ResolveDecisionRequest {
  requestId: string;
  optionId?: string | null;
  freeText?: string | null;
  approved?: boolean | null;
  reason?: string | null;
}

export type DecisionResolveOutcome =
  | { kind: "settled"; card: DecisionCardView }
  | { kind: "dispatched"; accepted: NodeCommandAccepted };

// --- Hub SSE ---

export type HubSseEventKind =
  | "node.updated"
  | "session.updated"
  | "decision.created"
  | "decision.updated"
  | "command.updated"
  | "mcp.catalog_updated"
  | "ui.config_updated"
  | "ui.reload_available"
  | "reset";

export interface HubSseEvent {
  id: string;
  kind: HubSseEventKind;
  nodeId?: string | null;
  data: unknown;
}

// --- Global Memory Hub ---

export type MemoryStatus = "candidate" | "approved" | "superseded" | "revoked";
export type MemoryCategory = "rule" | "preference" | "pitfall" | "decision";

export interface MemoryRecord {
  memoryId: string;
  ownerId: string;
  category: MemoryCategory;
  scope: string;
  title: string;
  body: string;
  status: MemoryStatus;
  revision: number;
  sourceNodeId?: string | null;
  sourceSessionId?: string | null;
  supersedesMemoryId?: string | null;
  decisionId?: string | null;
  createdAt: string;
  updatedAt: string;
  approvedAt?: string | null;
  revokedAt?: string | null;
  validAt?: string | null;
  invalidAt?: string | null;
}

export interface ProposeMemoryRequest {
  category: MemoryCategory;
  scope?: string;
  title: string;
  body: string;
  sourceSessionId?: string;
  supersedesMemoryId?: string;
}

export interface ProposeMemoryResponse {
  memory: MemoryRecord;
  decision: DecisionCardView;
}

export interface MemorySnapshotResponse {
  revision: number;
  estimatedTokens: number;
  maxTokens: number;
  truncated: boolean;
  omittedCount: number;
  renderedChars: number;
  memories: MemoryRecord[];
  renderedPrefix: string;
}

export interface DistillMemoriesRequest {
  maxCandidates?: number;
  lookbackHours?: number;
}

export interface DistillMemoriesResponse {
  runId: string;
  decisionsScanned: number;
  candidatesProposed: number;
  skippedDuplicates: number;
  weeklyRemaining: number;
  watermarkMicros: number;
  proposed: MemoryRecord[];
}

export interface MemorySearchHit {
  memory: MemoryRecord;
  rank: number;
  snippet: string;
}

// --- Document Lineage DAG ---

export type LineageDocKind = "idea" | "spec" | "plan" | "pr";
export type LineageDocStatus = "draft" | "frozen" | "superseded" | "archived";

export interface LineageDocRecord {
  docId: string;
  ownerId: string;
  parentDocId?: string | null;
  parentPinnedRevision?: number | null;
  kind: LineageDocKind;
  slug: string;
  title: string;
  bodyMarkdown: string;
  status: LineageDocStatus;
  revision: number;
  contentSha256: string;
  decisionId?: string | null;
  validAt: string;
  invalidAt?: string | null;
  createdAt: string;
  updatedAt: string;
  frozenAt?: string | null;
  drifted: boolean;
  driftReasons: string[];
}

export interface UpsertLineageDocRequest {
  slug: string;
  kind: LineageDocKind;
  title: string;
  bodyMarkdown: string;
  parentDocId?: string | null;
  expectedRevision?: number | null;
}

export interface SyncLineageParentRequest {
  expectedRevision: number;
}

export interface LineageAncestorStatus {
  docId: string;
  slug: string;
  kind: LineageDocKind;
  status: LineageDocStatus;
  revision: number;
  pinnedRevision?: number | null;
}

export interface LineageDriftReport {
  docId: string;
  slug: string;
  revision: number;
  status: LineageDocStatus;
  drifted: boolean;
  reasons: string[];
  ancestors: LineageAncestorStatus[];
}

export interface ProposeLineageFreezeResponse {
  doc: LineageDocRecord;
  decision: DecisionCardView;
}

export interface HubVersionResponse {
  serverVersion: string;
  protocolVersion: number;
  uiBuildId: string;
  latestNodeVersion?: string | null;
  androidLatestVersionCode?: number | null;
  androidLatestVersionName?: string | null;
  androidApkSha256?: string | null;
  androidApkDownloadPath?: string | null;
  releaseNotes?: string | null;
}

export interface ReleaseArtifactEntry {
  name: string;
  target?: string | null;
  version: string;
  sha256: string;
  sizeBytes: number;
}

export interface ReleaseManifest {
  version: string;
  releaseNotes?: string | null;
  androidVersionCode?: number | null;
  artifacts: ReleaseArtifactEntry[];
}

export interface NodeUpgradeDispatchResponse {
  dispatchedNodeIds: string[];
  targetVersion: string;
}

export interface AuthStatusResponse {
  authenticated: boolean;
  hasMasterPassword: boolean;
  passkeyCount: number;
  androidKeyCount: number;
  stepUpRequiredActions: string[];
}

// --- Server-Driven Runtime & SDUI ---

export interface CouncilLensSpec {
  id: string;
  label: string;
  prompt: string;
}

export interface NodeRuntimePolicy {
  revision: number;
  sha256: string;
  hookTimeoutMs: number;
  sessionSyncIntervalMs: number;
  sessionStartHeader: string;
  sessionStartDegradedBanner: string;
  reviewCouncilLenses: CouncilLensSpec[];
  maxCouncilQuestions: number;
  ideaTriagePrompt: string;
  ideaBatchLimit: number;
  extraRedactionPatterns: string[];
  correctionMarkers: string[];
}

export interface DynamicMcpToolRule {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
  actionKind: string;
  responseTemplate?: string | null;
}

export interface McpCatalogOverrides {
  revision: number;
  instructionsOverride?: string | null;
  descriptionOverrides: Record<string, string>;
  disabledTools: string[];
  dynamicTools: DynamicMcpToolRule[];
}

export interface SduiActionButton {
  label: string;
  method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  path: string;
  body?: Record<string, unknown> | null;
  tone?: string;
}

export interface SduiKeyValue {
  key: string;
  value: string;
}

export interface SduiBadge {
  label: string;
  tone?: string;
}

export interface SduiChoiceOption {
  id: string;
  label: string;
}

export type SduiBlock =
  | { kind: "section_header"; title: string; subtitle?: string | null }
  | { kind: "markdown_text"; markdown: string }
  | { kind: "key_value_grid"; items: SduiKeyValue[] }
  | { kind: "status_badge_row"; badges: SduiBadge[] }
  | { kind: "choice_group"; id: string; label: string; options: SduiChoiceOption[] }
  | { kind: "text_input"; id: string; label: string; placeholder?: string | null; multiline?: boolean }
  | { kind: "action_row"; actions: SduiActionButton[] }
  | { kind: "collapsible_group"; title: string; blocks: SduiBlock[] };

export interface SduiCardSpec {
  id: string;
  placement: string;
  title: string;
  subtitle?: string | null;
  blocks: SduiBlock[];
}

export interface UiBannerSpec {
  id: string;
  tone: string;
  message: string;
}

export interface UiThemeModeOverrides {
  accent?: string | null;
  canvas?: string | null;
  surface?: string | null;
}

export interface UiThemeOverrides {
  light?: UiThemeModeOverrides | null;
  dark?: UiThemeModeOverrides | null;
}

export interface UiFeatureFlags {
  showQuickIdeas: boolean;
  showReviewCouncil: boolean;
  showNightlyDistill: boolean;
  banner?: UiBannerSpec | null;
}

export interface UiBootstrapConfig {
  revision: number;
  strings: Record<string, Record<string, string>>;
  themeOverrides?: UiThemeOverrides | null;
  features: UiFeatureFlags;
  stepUpHints: string[];
  opsCards: SduiCardSpec[];
}

export interface UiBootstrapView {
  revision: number;
  etag: string;
  strings: Record<string, Record<string, string>>;
  themeOverrides?: UiThemeOverrides | null;
  features: UiFeatureFlags;
  stepUpHints: string[];
  opsCards: SduiCardSpec[];
}

export interface PasskeySummary {
  credentialId: string;
  name: string;
  createdAt: string;
  lastUsedAt?: string | null;
}

export interface AndroidKeySummary {
  keyId: string;
  deviceName: string;
  createdAt: string;
  lastUsedAt?: string | null;
}

export interface StepUpReceiptResponse {
  stepUpReceipt: string;
  actionScope: string;
  expiresAt: string;
}

export interface LineageSectionSummary {
  sectionSlug: string;
  headingLevel: number;
  title: string;
  headingPath: string[];
  startLine: number;
  endLine: number;
  subtreeEndLine: number;
  estimatedTokens: number;
  subtreeEstimatedTokens: number;
  contentSha256: string;
}

export interface LineageTocResponse {
  docId: string;
  slug: string;
  title: string;
  kind: LineageDocKind;
  status: LineageDocStatus;
  revision: number;
  parentDocId?: string | null;
  parentRevision?: number | null;
  totalEstimatedTokens: number;
  sections: LineageSectionSummary[];
}

export interface LineageSectionRead {
  docId: string;
  slug: string;
  docRevision: number;
  parentDocId?: string | null;
  parentRevision?: number | null;
  section: LineageSectionSummary;
  includeChildren: boolean;
  markdown: string;
}

export interface LineageSectionDiffEntry {
  sectionSlug: string;
  title: string;
  headingLevel: number;
  unifiedDiff: string;
}

export interface LineageRevisionDiff {
  docId: string;
  slug: string;
  fromRevision: number;
  toRevision: number;
  addedSections: LineageSectionSummary[];
  removedSections: LineageSectionSummary[];
  modifiedSections: LineageSectionDiffEntry[];
  hasChanges: boolean;
}

export interface PatchLineageSectionRequest {
  expectedRevision: number;
  content: string;
  summary?: string;
  includeChildren?: boolean;
}

export interface PatchLineageSectionResponse {
  doc: LineageDocRecord;
  concurrentlyChangedSections: string[];
}

export interface AutonomyJobRecord {
  jobId: string;
  ownerId: string;
  nodeId?: string | null;
  kind: "review_council" | "idea_triage" | "idea_batch_execute" | "transcript_distill";
  status: "queued" | "running" | "completed" | "failed" | "awaiting_decision";
  targetRef?: string | null;
  resultSummary?: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface QuickIdeaRecord {
  ideaId: string;
  ownerId: string;
  rawText: string;
  status: "inbox" | "triaging" | "queued_small" | "dispatched" | "done" | "archived";
  repoHint?: string | null;
  category?: "bug" | "feature" | "refactor" | "docs" | null;
  sizeBucket?: "small" | "large" | null;
  batchId?: string | null;
  lineageDocId?: string | null;
  sessionId?: string | null;
  proofSummary?: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface DispatchIdeaBatchResponse {
  batchId: string;
  jobId: string;
  dispatchedIdeas: QuickIdeaRecord[];
  batched: boolean;
}
