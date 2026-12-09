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
