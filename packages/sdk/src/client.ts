import { ArtifactIntegrityError, GesangApiError } from "./errors.js";
import {
  decodeAgentEventFrame,
  decodeHubEventFrame,
  isNonRetryableSseError,
  parseSseFrames,
  sleepWithSignal,
  type StreamEventsOptions,
  type StreamHubEventsOptions,
} from "./sse.js";
import type {
  AgentEvent,
  AndroidKeySummary,
  ApiProblem,
  AuthStatusResponse,
  CommandReceipt,
  CommandSubmission,
  ConversationState,
  CorrectionKind,
  CreateNodeEnrollmentRequest,
  DecisionCardView,
  DecisionResolveOutcome,
  DecisionStatus,
  DistillMemoriesRequest,
  DistillMemoriesResponse,
  GoalArtifactsResponse,
  GoalCommand,
  GoalPage,
  GoalSnapshot,
  Grant,
  GrantSelection,
  HeldChange,
  HubSseEvent,
  HubVersionResponse,
  AutonomyJobRecord,
  DispatchIdeaBatchResponse,
  QuickIdeaRecord,
  LineageDocRecord,
  LineageDriftReport,
  LineageRevisionDiff,
  LineageSectionRead,
  LineageTocResponse,
  PatchLineageSectionRequest,
  PatchLineageSectionResponse,
  LoopChange,
  LoopSettings,
  LoopSettingsPatch,
  LoopStanding,
  MemoryCategory,
  MemoryRecord,
  MemorySearchHit,
  MemorySnapshotResponse,
  MemoryStatus,
  ModelChoices,
  ModelSettingsSnapshot,
  ModelSettingsUpdate,
  NodeCommandAccepted,
  NodeEnrollmentResponse,
  NodeRecord,
  NodeUpgradeDispatchResponse,
  PasskeySummary,
  ProposeLineageFreezeResponse,
  ProposeMemoryRequest,
  ProposeMemoryResponse,
  PublishedArtifact,
  ReleaseManifest,
  RemoteSessionMessageView,
  RemoteSessionStatus,
  RemoteSessionView,
  ResolveDecisionRequest,
  Schedule,
  ScheduleDefinition,
  ServerConfiguration,
  SessionSnapshot,
  SpawnRemoteSessionRequest,
  StepUpReceiptResponse,
  UpsertLineageDocRequest,
  WebhookTrigger,
  WebhookTriggerDefinition,
} from "./types.js";

export type TokenProvider = string | (() => string | Promise<string>);

export interface GesangClientOptions {
  baseUrl: string;
  token?: TokenProvider | undefined;
  fetch?: typeof globalThis.fetch | undefined;
  headers?: Record<string, string> | undefined;
  onStepUpRequired?: ((actionScope: string) => Promise<string>) | undefined;
}

export interface ListGoalsOptions {
  limit: number;
  cursor?: Record<string, unknown> | string | undefined;
}

export interface SubmitCommandInput<C = GoalCommand> {
  requestId?: string | undefined;
  authorization: CommandSubmission<C>["authorization"];
  command: C;
}

export interface DownloadArtifactOptions {
  expectedSha256?: string | undefined;
}

export interface DownloadedArtifact {
  bytes: Uint8Array;
  sha256: string;
  contentType: string | null;
  filename: string | null;
}

export class GesangClient {
  private readonly baseUrl: string;
  private readonly tokenProvider: TokenProvider | undefined;
  private readonly fetchImpl: typeof globalThis.fetch;
  private readonly defaultHeaders: Record<string, string>;
  private readonly onStepUpRequired: ((actionScope: string) => Promise<string>) | undefined;

  constructor(options: GesangClientOptions) {
    this.baseUrl = options.baseUrl.replace(/\/+$/, "");
    this.tokenProvider = options.token;
    this.fetchImpl = options.fetch ?? globalThis.fetch.bind(globalThis);
    this.defaultHeaders = { ...(options.headers ?? {}) };
    this.onStepUpRequired = options.onStepUpRequired;
  }

  async configuration(signal?: AbortSignal): Promise<ServerConfiguration> {
    return this.requestJson<ServerConfiguration>("GET", "/.well-known/gesang-configuration", {
      authenticated: false,
      signal,
    });
  }

  async openapi(signal?: AbortSignal): Promise<Record<string, unknown>> {
    return this.requestJson<Record<string, unknown>>("GET", "/v1/openapi.json", {
      authenticated: false,
      signal,
    });
  }

  async self(signal?: AbortSignal): Promise<SessionSnapshot> {
    return this.requestJson<SessionSnapshot>("GET", "/v1/self", { signal });
  }

  async putGrant(
    agentId: string,
    selection: GrantSelection,
    signal?: AbortSignal,
  ): Promise<Grant> {
    return this.requestJson<Grant>(
      "PUT",
      `/v1/agents/${encodeURIComponent(agentId)}/grant`,
      { body: selection, signal },
    );
  }

  async deleteGrant(agentId: string, grantId: string, signal?: AbortSignal): Promise<void> {
    await this.requestEmpty(
      "DELETE",
      `/v1/agents/${encodeURIComponent(agentId)}/grant/${encodeURIComponent(grantId)}`,
      { signal },
    );
  }

  async submitCommand<C = GoalCommand>(
    agentId: string,
    submission: SubmitCommandInput<C>,
    signal?: AbortSignal,
  ): Promise<CommandReceipt> {
    const payload: CommandSubmission<C> = {
      requestId: submission.requestId ?? globalThis.crypto.randomUUID(),
      authorization: submission.authorization,
      command: submission.command,
    };
    return this.requestJson<CommandReceipt>(
      "POST",
      `/v1/agents/${encodeURIComponent(agentId)}/commands`,
      { body: payload, signal },
    );
  }

  async requestStatus(requestId: string, signal?: AbortSignal): Promise<CommandReceipt> {
    return this.requestJson<CommandReceipt>(
      "GET",
      `/v1/requests/${encodeURIComponent(requestId)}`,
      { signal },
    );
  }

  async listGoals(
    agentId: string,
    options: ListGoalsOptions,
    signal?: AbortSignal,
  ): Promise<GoalPage> {
    const params = new URLSearchParams({ limit: String(options.limit) });
    if (options.cursor !== undefined) {
      params.set(
        "cursor",
        typeof options.cursor === "string" ? options.cursor : JSON.stringify(options.cursor),
      );
    }
    return this.requestJson<GoalPage>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/goals?${params.toString()}`,
      { signal },
    );
  }

  async getGoal(agentId: string, goalId: string, signal?: AbortSignal): Promise<GoalSnapshot> {
    return this.requestJson<GoalSnapshot>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/goals/${encodeURIComponent(goalId)}`,
      { signal },
    );
  }

  async getConversation(
    agentId: string,
    goalId: string,
    signal?: AbortSignal,
  ): Promise<ConversationState> {
    return this.requestJson<ConversationState>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/goals/${encodeURIComponent(goalId)}/conversation`,
      { signal },
    );
  }

  async listArtifacts(
    agentId: string,
    goalId: string,
    signal?: AbortSignal,
  ): Promise<GoalArtifactsResponse<PublishedArtifact>> {
    return this.requestJson<GoalArtifactsResponse<PublishedArtifact>>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/goals/${encodeURIComponent(goalId)}/artifacts`,
      { signal },
    );
  }

  async downloadArtifact(
    agentId: string,
    goalId: string,
    artifactId: string,
    options?: DownloadArtifactOptions,
    signal?: AbortSignal,
  ): Promise<DownloadedArtifact> {
    const response = await this.rawRequest(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/goals/${encodeURIComponent(goalId)}/artifacts/${encodeURIComponent(artifactId)}`,
      { signal },
    );
    const buffer = await response.arrayBuffer();
    const bytes = new Uint8Array(buffer);
    const actualSha256 = await sha256Hex(bytes);

    const digestHeader = response.headers.get("content-digest");
    const headerSha256 = digestHeader ? parseContentDigestSha256(digestHeader) : undefined;
    if (headerSha256 && headerSha256 !== actualSha256) {
      throw new ArtifactIntegrityError(headerSha256, actualSha256);
    }
    if (options?.expectedSha256) {
      const normalized = options.expectedSha256.toLowerCase();
      if (normalized !== actualSha256) {
        throw new ArtifactIntegrityError(normalized, actualSha256);
      }
    }

    return {
      bytes,
      sha256: actualSha256,
      contentType: response.headers.get("content-type"),
      filename: parseContentDispositionFilename(response.headers.get("content-disposition")),
    };
  }

  async *streamEvents(
    agentId: string,
    options: StreamEventsOptions = {},
  ): AsyncGenerator<AgentEvent> {
    const reconnect = options.reconnect ?? true;
    const reconnectDelayMs = options.reconnectDelayMs ?? 1000;
    const maxAttempts = options.maxReconnectAttempts ?? Number.POSITIVE_INFINITY;
    let cursor = options.lastEventId !== undefined ? String(options.lastEventId) : undefined;
    let attempt = 0;

    const params = new URLSearchParams();
    if (options.goalId !== undefined) params.set("goalId", options.goalId);
    if (options.conversationId !== undefined) {
      params.set("conversationId", String(options.conversationId));
    }
    const query = params.toString();
    const path = `/v1/agents/${encodeURIComponent(agentId)}/events${query ? `?${query}` : ""}`;

    while (!options.signal?.aborted) {
      try {
        const headers: Record<string, string> = {
          Accept: "text/event-stream",
        };
        if (cursor !== undefined) {
          headers["Last-Event-ID"] = cursor;
        }
        const response = await this.rawRequest("GET", path, {
          headers,
          signal: options.signal,
        });
        if (!response.body) {
          throw new Error("SSE response missing readable body");
        }
        attempt = 0;
        for await (const frame of parseSseFrames(response.body, options.signal)) {
          if (options.signal?.aborted) return;
          if (!frame.data) continue;
          const event = decodeAgentEventFrame(frame);
          if (event.id > 0) {
            cursor = String(event.id);
          } else if (frame.id !== undefined) {
            cursor = frame.id;
          }
          if (event.kind === "resync_required" && options.onResyncRequired) {
            await options.onResyncRequired(event);
          }
          yield event;
        }
        if (!reconnect || options.signal?.aborted) {
          return;
        }
      } catch (error) {
        if (options.signal?.aborted) {
          return;
        }
        if (!reconnect || isNonRetryableSseError(error) || attempt >= maxAttempts) {
          throw error;
        }
        options.onError?.(error);
      }
      attempt++;
      if (attempt > maxAttempts) {
        return;
      }
      await sleepWithSignal(reconnectDelayMs, options.signal);
    }
  }

  async models(agentId: string, signal?: AbortSignal): Promise<ModelChoices> {
    return this.requestJson<ModelChoices>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/models`,
      { signal },
    );
  }

  async modelSettings(agentId: string, signal?: AbortSignal): Promise<ModelSettingsSnapshot> {
    return this.requestJson<ModelSettingsSnapshot>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/model-settings`,
      { signal },
    );
  }

  async updateModelSettings(
    agentId: string,
    update: ModelSettingsUpdate,
    signal?: AbortSignal,
  ): Promise<void> {
    await this.requestEmpty(
      "PUT",
      `/v1/agents/${encodeURIComponent(agentId)}/model-settings`,
      { body: update, signal },
    );
  }

  async rsiStanding(agentId: string, signal?: AbortSignal): Promise<LoopStanding> {
    return this.requestJson<LoopStanding>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/standing`,
      { signal },
    );
  }

  async rsiChanges(agentId: string, signal?: AbortSignal): Promise<LoopChange[]> {
    return this.requestJson<LoopChange[]>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/changes`,
      { signal },
    );
  }

  async rsiHeld(agentId: string, signal?: AbortSignal): Promise<HeldChange[]> {
    return this.requestJson<HeldChange[]>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/held`,
      { signal },
    );
  }

  async rsiCorrections(agentId: string, signal?: AbortSignal): Promise<CorrectionKind[]> {
    return this.requestJson<CorrectionKind[]>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/corrections`,
      { signal },
    );
  }

  async rsiUndo(agentId: string, id: string, signal?: AbortSignal): Promise<void> {
    await this.requestEmpty(
      "POST",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/undo`,
      { body: { id }, signal },
    );
  }

  async rsiDecideHeld(
    agentId: string,
    id: string,
    approve: boolean,
    signal?: AbortSignal,
  ): Promise<void> {
    await this.requestEmpty(
      "POST",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/held/${encodeURIComponent(id)}/decide`,
      { body: { approve }, signal },
    );
  }

  async rsiAnswerCorrection(
    agentId: string,
    key: string,
    learn: boolean,
    signal?: AbortSignal,
  ): Promise<void> {
    await this.requestEmpty(
      "POST",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/corrections/${encodeURIComponent(key)}/answer`,
      { body: { learn }, signal },
    );
  }

  async rsiSettings(agentId: string, signal?: AbortSignal): Promise<LoopSettings> {
    return this.requestJson<LoopSettings>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/settings`,
      { signal },
    );
  }

  async updateRsiSettings(
    agentId: string,
    patch: LoopSettingsPatch,
    signal?: AbortSignal,
  ): Promise<LoopSettings> {
    return this.requestJson<LoopSettings>(
      "PUT",
      `/v1/agents/${encodeURIComponent(agentId)}/rsi/settings`,
      { body: patch, signal },
    );
  }

  async listSchedules(agentId: string, signal?: AbortSignal): Promise<Schedule[]> {
    return this.requestJson<Schedule[]>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/schedules`,
      { signal },
    );
  }

  async createSchedule(
    agentId: string,
    definition: ScheduleDefinition,
    signal?: AbortSignal,
  ): Promise<Schedule> {
    return this.requestJson<Schedule>(
      "POST",
      `/v1/agents/${encodeURIComponent(agentId)}/schedules`,
      { body: definition, signal },
    );
  }

  async deleteSchedule(
    agentId: string,
    scheduleId: string,
    signal?: AbortSignal,
  ): Promise<void> {
    await this.requestEmpty(
      "DELETE",
      `/v1/agents/${encodeURIComponent(agentId)}/schedules/${encodeURIComponent(scheduleId)}`,
      { signal },
    );
  }

  async listWebhooks(agentId: string, signal?: AbortSignal): Promise<WebhookTrigger[]> {
    return this.requestJson<WebhookTrigger[]>(
      "GET",
      `/v1/agents/${encodeURIComponent(agentId)}/webhooks`,
      { signal },
    );
  }

  async createWebhook(
    agentId: string,
    definition: WebhookTriggerDefinition,
    signal?: AbortSignal,
  ): Promise<WebhookTrigger> {
    return this.requestJson<WebhookTrigger>(
      "POST",
      `/v1/agents/${encodeURIComponent(agentId)}/webhooks`,
      { body: definition, signal },
    );
  }

  async deleteWebhook(
    agentId: string,
    webhookId: string,
    signal?: AbortSignal,
  ): Promise<void> {
    await this.requestEmpty(
      "DELETE",
      `/v1/agents/${encodeURIComponent(agentId)}/webhooks/${encodeURIComponent(webhookId)}`,
      { signal },
    );
  }

  // --- Multi-Host Nodes & Remote Sessions ---

  async listNodes(signal?: AbortSignal): Promise<NodeRecord[]> {
    return this.requestJson<NodeRecord[]>("GET", "/v1/nodes", { signal });
  }

  async createNodeEnrollment(
    input: CreateNodeEnrollmentRequest,
    signal?: AbortSignal,
  ): Promise<NodeEnrollmentResponse> {
    return this.requestJson<NodeEnrollmentResponse>("POST", "/v1/nodes/enrollments", {
      body: input,
      signal,
    });
  }

  async revokeNode(nodeId: string, signal?: AbortSignal): Promise<void> {
    await this.requestEmpty("DELETE", `/v1/nodes/${encodeURIComponent(nodeId)}`, { signal });
  }

  async listRemoteSessions(
    filters?: { nodeId?: string; tag?: string; status?: RemoteSessionStatus },
    signal?: AbortSignal,
  ): Promise<RemoteSessionView[]> {
    const params = new URLSearchParams();
    if (filters?.nodeId) params.set("nodeId", filters.nodeId);
    if (filters?.tag) params.set("tag", filters.tag);
    if (filters?.status) params.set("status", filters.status);
    const qs = params.toString();
    return this.requestJson<RemoteSessionView[]>(
      "GET",
      `/v1/nodes/sessions${qs ? `?${qs}` : ""}`,
      { signal },
    );
  }

  async fetchRemoteMessages(
    nodeId: string,
    sessionId: string,
    limit?: number,
    signal?: AbortSignal,
  ): Promise<RemoteSessionMessageView[]> {
    const qs = limit !== undefined ? `?limit=${encodeURIComponent(String(limit))}` : "";
    return this.requestJson<RemoteSessionMessageView[]>(
      "GET",
      `/v1/nodes/${encodeURIComponent(nodeId)}/sessions/${encodeURIComponent(sessionId)}/messages${qs}`,
      { signal },
    );
  }

  async sendRemoteMessage(
    nodeId: string,
    sessionId: string,
    text: string,
    requestId?: string,
    signal?: AbortSignal,
  ): Promise<NodeCommandAccepted> {
    const stableRequestId = requestId ?? globalThis.crypto.randomUUID();
    return this.requestJson<NodeCommandAccepted>(
      "POST",
      `/v1/nodes/${encodeURIComponent(nodeId)}/sessions/${encodeURIComponent(sessionId)}/messages`,
      { body: { requestId: stableRequestId, text }, signal },
    );
  }

  async spawnRemoteSession(
    nodeId: string,
    input: Omit<SpawnRemoteSessionRequest, "requestId"> & { requestId?: string },
    signal?: AbortSignal,
  ): Promise<NodeCommandAccepted> {
    const stableRequestId = input.requestId ?? globalThis.crypto.randomUUID();
    return this.requestJson<NodeCommandAccepted>(
      "POST",
      `/v1/nodes/${encodeURIComponent(nodeId)}/sessions`,
      { body: { ...input, requestId: stableRequestId }, signal },
    );
  }

  // --- Unified Decisions ---

  async listDecisions(
    filters?: { status?: DecisionStatus; nodeId?: string },
    signal?: AbortSignal,
  ): Promise<DecisionCardView[]> {
    const params = new URLSearchParams();
    if (filters?.status) params.set("status", filters.status);
    if (filters?.nodeId) params.set("nodeId", filters.nodeId);
    const qs = params.toString();
    return this.requestJson<DecisionCardView[]>(
      "GET",
      `/v1/decisions${qs ? `?${qs}` : ""}`,
      { signal },
    );
  }

  async resolveDecision(
    decisionId: string,
    input: Omit<ResolveDecisionRequest, "requestId"> & { requestId?: string },
    signal?: AbortSignal,
  ): Promise<DecisionResolveOutcome> {
    const stableRequestId = input.requestId ?? globalThis.crypto.randomUUID();
    const response = await this.rawRequest(
      "POST",
      `/v1/decisions/${encodeURIComponent(decisionId)}/resolve`,
      { body: { ...input, requestId: stableRequestId }, signal },
    );
    if (response.status === 200) {
      const card = (await response.json()) as DecisionCardView;
      return { kind: "settled", card };
    }
    const accepted = (await response.json()) as NodeCommandAccepted;
    return { kind: "dispatched", accepted };
  }

  // --- Hub SSE Stream ---

  async *streamHubEvents(options: StreamHubEventsOptions = {}): AsyncGenerator<HubSseEvent> {
    const reconnect = options.reconnect ?? true;
    const baseDelay = options.reconnectDelayMs ?? 1000;
    const maxAttempts = options.maxReconnectAttempts ?? Infinity;
    let cursor: string | undefined = options.lastEventId;
    let attempts = 0;

    while (!options.signal?.aborted) {
      const headers: Record<string, string> = { Accept: "text/event-stream" };
      if (cursor !== undefined && cursor.length > 0) {
        headers["Last-Event-ID"] = cursor;
      }

      let response: Response;
      try {
        response = await this.rawRequest("GET", "/v1/hub/events", {
          headers,
          signal: options.signal,
        });
      } catch (err) {
        if (options.signal?.aborted) {
          return;
        }
        options.onError?.(err);
        if (!reconnect || isNonRetryableSseError(err) || attempts >= maxAttempts) {
          throw err;
        }
        attempts++;
        const delay = Math.min(baseDelay * 2 ** (attempts - 1), 15_000);
        await sleepWithSignal(delay, options.signal);
        continue;
      }

      if (!response.body) {
        if (!reconnect || attempts >= maxAttempts) {
          return;
        }
        attempts++;
        await sleepWithSignal(baseDelay, options.signal);
        continue;
      }

      attempts = 0;
      options.onOpen?.();
      try {
        for await (const frame of parseSseFrames(response.body, options.signal)) {
          if (options.signal?.aborted) {
            return;
          }
          const event = decodeHubEventFrame(frame);
          if (event.kind === "reset") {
            cursor = undefined;
            await options.onReset?.(event);
            yield event;
            continue;
          }
          if (event.id) {
            cursor = event.id;
          }
          yield event;
        }
      } catch (err) {
        if (options.signal?.aborted) {
          return;
        }
        options.onError?.(err);
        if (!reconnect || attempts >= maxAttempts) {
          throw err;
        }
      }

      if (!reconnect || options.signal?.aborted || attempts >= maxAttempts) {
        return;
      }
      attempts++;
      const delay = Math.min(baseDelay * 2 ** (attempts - 1), 15_000);
      await sleepWithSignal(delay, options.signal);
    }
  }

  // --- Global Memory Hub ---

  async listMemories(
    filters?: { status?: MemoryStatus; category?: MemoryCategory },
    signal?: AbortSignal,
  ): Promise<MemoryRecord[]> {
    const params = new URLSearchParams();
    if (filters?.status) params.set("status", filters.status);
    if (filters?.category) params.set("category", filters.category);
    const qs = params.toString();
    return this.requestJson<MemoryRecord[]>("GET", `/v1/memory${qs ? `?${qs}` : ""}`, { signal });
  }

  async searchMemories(
    q: string,
    limit?: number,
    signal?: AbortSignal,
  ): Promise<MemorySearchHit[]> {
    const params = new URLSearchParams({ q });
    if (limit !== undefined) params.set("limit", String(limit));
    return this.requestJson<MemorySearchHit[]>(
      "GET",
      `/v1/memory/search?${params.toString()}`,
      { signal },
    );
  }

  async memorySnapshot(
    options?: { mode?: "full" | "compact"; maxTokens?: number; maxChars?: number },
    signal?: AbortSignal,
  ): Promise<MemorySnapshotResponse> {
    const params = new URLSearchParams();
    if (options?.mode) params.set("mode", options.mode);
    if (options?.maxTokens !== undefined) params.set("maxTokens", String(options.maxTokens));
    if (options?.maxChars !== undefined) params.set("maxChars", String(options.maxChars));
    const qs = params.toString();
    return this.requestJson<MemorySnapshotResponse>(
      "GET",
      `/v1/memory/snapshot${qs ? `?${qs}` : ""}`,
      { signal },
    );
  }

  async proposeMemory(
    input: ProposeMemoryRequest,
    signal?: AbortSignal,
  ): Promise<ProposeMemoryResponse> {
    return this.requestJson<ProposeMemoryResponse>("POST", "/v1/memory/propose", {
      body: input,
      signal,
    });
  }

  async revokeMemory(memoryId: string, signal?: AbortSignal): Promise<MemoryRecord> {
    return this.requestJson<MemoryRecord>(
      "POST",
      `/v1/memory/${encodeURIComponent(memoryId)}/revoke`,
      { signal },
    );
  }

  async distillMemories(
    input?: DistillMemoriesRequest,
    signal?: AbortSignal,
  ): Promise<DistillMemoriesResponse> {
    return this.requestJson<DistillMemoriesResponse>("POST", "/v1/memory/distill", {
      body: input ?? {},
      signal,
    });
  }

  // --- Document Lineage DAG ---

  async listLineageDocs(signal?: AbortSignal): Promise<LineageDocRecord[]> {
    return this.requestJson<LineageDocRecord[]>("GET", "/v1/lineage", { signal });
  }

  async getLineageDoc(docId: string, signal?: AbortSignal): Promise<LineageDocRecord> {
    return this.requestJson<LineageDocRecord>(
      "GET",
      `/v1/lineage/${encodeURIComponent(docId)}`,
      { signal },
    );
  }

  async checkLineageDrift(docId: string, signal?: AbortSignal): Promise<LineageDriftReport> {
    return this.requestJson<LineageDriftReport>(
      "GET",
      `/v1/lineage/${encodeURIComponent(docId)}/drift`,
      { signal },
    );
  }

  async upsertLineageDoc(
    input: UpsertLineageDocRequest,
    signal?: AbortSignal,
  ): Promise<LineageDocRecord> {
    return this.requestJson<LineageDocRecord>("POST", "/v1/lineage", {
      body: input,
      signal,
    });
  }

  async syncLineageParent(
    docId: string,
    expectedRevision: number,
    signal?: AbortSignal,
  ): Promise<LineageDocRecord> {
    return this.requestJson<LineageDocRecord>(
      "POST",
      `/v1/lineage/${encodeURIComponent(docId)}/sync-parent`,
      { body: { expectedRevision }, signal },
    );
  }

  async proposeLineageFreeze(
    docId: string,
    signal?: AbortSignal,
  ): Promise<ProposeLineageFreezeResponse> {
    return this.requestJson<ProposeLineageFreezeResponse>(
      "POST",
      `/v1/lineage/${encodeURIComponent(docId)}/propose-freeze`,
      { signal },
    );
  }

  async lineageToc(
    docId: string,
    revision?: number,
    signal?: AbortSignal,
  ): Promise<LineageTocResponse> {
    const query = revision !== undefined ? `?revision=${encodeURIComponent(String(revision))}` : "";
    return this.requestJson<LineageTocResponse>(
      "GET",
      `/v1/lineage/${encodeURIComponent(docId)}/toc${query}`,
      { signal },
    );
  }

  async lineageReadSection(
    docId: string,
    sectionSlug: string,
    options?: { includeChildren?: boolean; revision?: number },
    signal?: AbortSignal,
  ): Promise<LineageSectionRead> {
    const params = new URLSearchParams();
    if (options?.includeChildren !== undefined) {
      params.set("includeChildren", String(options.includeChildren));
    }
    if (options?.revision !== undefined) {
      params.set("revision", String(options.revision));
    }
    const qs = params.toString();
    return this.requestJson<LineageSectionRead>(
      "GET",
      `/v1/lineage/${encodeURIComponent(docId)}/sections/${encodeURIComponent(sectionSlug)}${qs ? `?${qs}` : ""}`,
      { signal },
    );
  }

  async lineageDiff(
    docId: string,
    fromRevision: number,
    options?: { toRevision?: number; acknowledge?: boolean },
    signal?: AbortSignal,
  ): Promise<LineageRevisionDiff> {
    const params = new URLSearchParams();
    params.set("fromRevision", String(fromRevision));
    if (options?.toRevision !== undefined) {
      params.set("toRevision", String(options.toRevision));
    }
    if (options?.acknowledge !== undefined) {
      params.set("acknowledge", String(options.acknowledge));
    }
    return this.requestJson<LineageRevisionDiff>(
      "GET",
      `/v1/lineage/${encodeURIComponent(docId)}/diff?${params.toString()}`,
      { signal },
    );
  }

  async patchLineageSection(
    docId: string,
    sectionSlug: string,
    req: PatchLineageSectionRequest,
    signal?: AbortSignal,
  ): Promise<PatchLineageSectionResponse> {
    return this.requestJson<PatchLineageSectionResponse>(
      "PATCH",
      `/v1/lineage/${encodeURIComponent(docId)}/sections/${encodeURIComponent(sectionSlug)}`,
      { body: req, signal },
    );
  }

  async triggerReviewCouncil(
    docId: string,
    signal?: AbortSignal,
  ): Promise<AutonomyJobRecord> {
    return this.requestJson<AutonomyJobRecord>(
      "POST",
      `/v1/lineage/${encodeURIComponent(docId)}/review-council`,
      { signal },
    );
  }

  async triggerTranscriptDistill(signal?: AbortSignal): Promise<AutonomyJobRecord> {
    return this.requestJson<AutonomyJobRecord>(
      "POST",
      "/v1/memory/distill-transcripts",
      { signal },
    );
  }

  async listQuickIdeas(signal?: AbortSignal): Promise<QuickIdeaRecord[]> {
    return this.requestJson<QuickIdeaRecord[]>("GET", "/v1/ideas", { signal });
  }

  async createQuickIdea(
    rawText: string,
    options?: { repoHint?: string; preferredNodeId?: string },
    signal?: AbortSignal,
  ): Promise<QuickIdeaRecord> {
    return this.requestJson<QuickIdeaRecord>("POST", "/v1/ideas", {
      body: {
        rawText,
        repoHint: options?.repoHint,
        preferredNodeId: options?.preferredNodeId,
      },
      signal,
    });
  }

  async dispatchIdeaBatch(
    options?: { repoHint?: string; ideaIds?: string[]; maxBatchSize?: number },
    signal?: AbortSignal,
  ): Promise<DispatchIdeaBatchResponse> {
    return this.requestJson<DispatchIdeaBatchResponse>("POST", "/v1/ideas/dispatch-batch", {
      body: {
        repoHint: options?.repoHint,
        ideaIds: options?.ideaIds ?? [],
        maxBatchSize: options?.maxBatchSize ?? 5,
      },
      signal,
    });
  }

  async getHubVersion(signal?: AbortSignal): Promise<HubVersionResponse> {
    return this.requestJson<HubVersionResponse>("GET", "/v1/version", { signal });
  }

  async getReleaseManifest(signal?: AbortSignal): Promise<ReleaseManifest> {
    return this.requestJson<ReleaseManifest>("GET", "/v1/releases/manifest", { signal });
  }

  async upgradeNode(
    nodeId: string,
    targetVersion?: string,
    signal?: AbortSignal,
  ): Promise<NodeUpgradeDispatchResponse> {
    const body = targetVersion ? { targetVersion } : {};
    return this.requestJson<NodeUpgradeDispatchResponse>(
      "POST",
      `/v1/nodes/${encodeURIComponent(nodeId)}/upgrade`,
      { body, signal },
    );
  }

  async upgradeAllNodes(
    targetVersion?: string,
    signal?: AbortSignal,
  ): Promise<NodeUpgradeDispatchResponse> {
    const body = targetVersion ? { targetVersion } : {};
    return this.requestJson<NodeUpgradeDispatchResponse>("POST", "/v1/nodes/upgrade-all", {
      body,
      signal,
    });
  }

  async getAuthStatus(signal?: AbortSignal): Promise<AuthStatusResponse> {
    return this.requestJson<AuthStatusResponse>("GET", "/v1/auth/status", { signal });
  }

  async loginWithPassword(
    password: string,
    options?: { issueBearer?: boolean; deviceName?: string },
    signal?: AbortSignal,
  ): Promise<{ ok: boolean; ownerId: string; accessToken?: string }> {
    return this.requestJson<{ ok: boolean; ownerId: string; accessToken?: string }>(
      "POST",
      "/v1/auth/password",
      {
        authenticated: false,
        body: {
          password,
          issueBearer: options?.issueBearer ?? false,
          deviceName: options?.deviceName,
        },
        signal,
      },
    );
  }

  async logoutSession(signal?: AbortSignal): Promise<void> {
    await this.requestEmpty("POST", "/v1/auth/logout", { signal });
  }

  async changePassword(
    newPassword: string,
    options?: { currentPassword?: string; stepUpReceipt?: string },
    signal?: AbortSignal,
  ): Promise<{ ok: boolean }> {
    const headers: Record<string, string> = {};
    if (options?.stepUpReceipt) headers["X-Gesang-Step-Up"] = options.stepUpReceipt;
    return this.requestJson<{ ok: boolean }>("POST", "/v1/auth/change-password", {
      body: {
        currentPassword: options?.currentPassword,
        newPassword,
      },
      headers,
      signal,
    });
  }

  async listPasskeys(signal?: AbortSignal): Promise<PasskeySummary[]> {
    return this.requestJson<PasskeySummary[]>("GET", "/v1/auth/passkeys", { signal });
  }

  async listAndroidKeys(signal?: AbortSignal): Promise<AndroidKeySummary[]> {
    return this.requestJson<AndroidKeySummary[]>("GET", "/v1/auth/android-keys", { signal });
  }

  async deletePasskey(
    credentialId: string,
    stepUpReceipt?: string,
    signal?: AbortSignal,
  ): Promise<void> {
    const headers: Record<string, string> = {};
    if (stepUpReceipt) headers["X-Gesang-Step-Up"] = stepUpReceipt;
    await this.requestEmpty(
      "DELETE",
      `/v1/auth/passkeys/${encodeURIComponent(credentialId)}`,
      { headers, signal },
    );
  }

  async passkeyRegisterOptions(
    signal?: AbortSignal,
  ): Promise<{ challengeId: string; options: Record<string, unknown> }> {
    return this.requestJson("POST", "/v1/auth/passkeys/register/options", { signal });
  }

  async passkeyRegisterVerify(
    challengeId: string,
    credential: unknown,
    name?: string,
    signal?: AbortSignal,
  ): Promise<{ ok: boolean; credentialId: string; name: string }> {
    return this.requestJson("POST", "/v1/auth/passkeys/register/verify", {
      body: { challengeId, credential, name },
      signal,
    });
  }

  async passkeyLoginOptions(
    signal?: AbortSignal,
  ): Promise<{ challengeId: string; options: Record<string, unknown> }> {
    return this.requestJson("POST", "/v1/auth/passkeys/login/options", {
      authenticated: false,
      signal,
    });
  }

  async passkeyLoginVerify(
    challengeId: string,
    credential: unknown,
    signal?: AbortSignal,
  ): Promise<{ ok: boolean; ownerId: string }> {
    return this.requestJson("POST", "/v1/auth/passkeys/login/verify", {
      authenticated: false,
      body: { challengeId, credential },
      signal,
    });
  }

  async passkeyReauthOptions(
    actionScope: string,
    signal?: AbortSignal,
  ): Promise<{ challengeId: string; options: Record<string, unknown> }> {
    return this.requestJson("POST", "/v1/auth/passkeys/reauth/options", {
      body: { actionScope },
      signal,
    });
  }

  async passkeyReauthVerify(
    challengeId: string,
    credential: unknown,
    signal?: AbortSignal,
  ): Promise<StepUpReceiptResponse> {
    return this.requestJson("POST", "/v1/auth/passkeys/reauth/verify", {
      body: { challengeId, credential },
      signal,
    });
  }

  // --- Server-Driven Runtime & SDUI ---

  async getUiBootstrap(signal?: AbortSignal): Promise<import("./types.js").UiBootstrapView> {
    return this.requestJson("GET", "/v1/ui/bootstrap", { signal });
  }

  async getNodePolicy(signal?: AbortSignal): Promise<import("./types.js").NodeRuntimePolicy> {
    return this.requestJson("GET", "/v1/runtime/node-policy", { signal });
  }

  async updateNodePolicy(
    policy: import("./types.js").NodeRuntimePolicy,
    stepUpReceipt?: string,
    signal?: AbortSignal,
  ): Promise<import("./types.js").NodeRuntimePolicy> {
    const headers: Record<string, string> = {};
    if (stepUpReceipt) headers["X-Gesang-Step-Up"] = stepUpReceipt;
    return this.requestJson("PUT", "/v1/runtime/node-policy", {
      body: policy,
      headers,
      signal,
    });
  }

  async getMcpOverrides(signal?: AbortSignal): Promise<import("./types.js").McpCatalogOverrides> {
    return this.requestJson("GET", "/v1/runtime/mcp-overrides", { signal });
  }

  async updateMcpOverrides(
    overrides: import("./types.js").McpCatalogOverrides,
    stepUpReceipt?: string,
    signal?: AbortSignal,
  ): Promise<import("./types.js").McpCatalogOverrides> {
    const headers: Record<string, string> = {};
    if (stepUpReceipt) headers["X-Gesang-Step-Up"] = stepUpReceipt;
    return this.requestJson("PUT", "/v1/runtime/mcp-overrides", {
      body: overrides,
      headers,
      signal,
    });
  }

  async getUiConfig(signal?: AbortSignal): Promise<import("./types.js").UiBootstrapConfig> {
    return this.requestJson("GET", "/v1/runtime/ui-config", { signal });
  }

  async updateUiConfig(
    config: import("./types.js").UiBootstrapConfig,
    stepUpReceipt?: string,
    signal?: AbortSignal,
  ): Promise<import("./types.js").UiBootstrapConfig> {
    const headers: Record<string, string> = {};
    if (stepUpReceipt) headers["X-Gesang-Step-Up"] = stepUpReceipt;
    return this.requestJson("PUT", "/v1/runtime/ui-config", {
      body: config,
      headers,
      signal,
    });
  }

  async callDynamicAction(
    method: string,
    path: string,
    body?: Record<string, unknown> | null,
    signal?: AbortSignal,
  ): Promise<unknown> {
    if (!path.startsWith("/v1/") || path.includes("..") || path.includes("://")) {
      throw new Error("Unsafe SDUI action path");
    }
    return this.requestJson(method, path, {
      ...(body !== undefined && body !== null ? { body } : {}),
      signal,
    });
  }

  private async requestJson<T>(
    method: string,
    path: string,
    options: {
      authenticated?: boolean | undefined;
      body?: unknown;
      headers?: Record<string, string> | undefined;
      signal?: AbortSignal | undefined;
    } = {},
  ): Promise<T> {
    const response = await this.rawRequest(method, path, options);
    return (await response.json()) as T;
  }

  private async requestEmpty(
    method: string,
    path: string,
    options: {
      authenticated?: boolean | undefined;
      body?: unknown;
      headers?: Record<string, string> | undefined;
      signal?: AbortSignal | undefined;
    } = {},
  ): Promise<void> {
    const response = await this.rawRequest(method, path, options);
    await response.arrayBuffer().catch(() => undefined);
  }

  private async rawRequest(
    method: string,
    path: string,
    options: {
      authenticated?: boolean | undefined;
      body?: unknown;
      headers?: Record<string, string> | undefined;
      signal?: AbortSignal | undefined;
    } = {},
  ): Promise<Response> {
    const headers = new Headers(this.defaultHeaders);
    if (options.headers) {
      for (const [k, v] of Object.entries(options.headers)) {
        headers.set(k, v);
      }
    }
    if (options.authenticated !== false && this.tokenProvider !== undefined) {
      const token =
        typeof this.tokenProvider === "function"
          ? await this.tokenProvider()
          : this.tokenProvider;
      if (token && token.trim().length > 0 && token !== "cookie-session") {
        headers.set("Authorization", `Bearer ${token}`);
      }
    }
    let body: string | undefined;
    if (options.body !== undefined) {
      headers.set("Content-Type", "application/json");
      body = JSON.stringify(options.body);
    }
    const init: RequestInit = { method, headers, credentials: "include" };
    if (body !== undefined) init.body = body;
    if (options.signal !== undefined) init.signal = options.signal;

    const response = await this.fetchImpl(`${this.baseUrl}${path}`, init);
    if (
      response.status === 428 &&
      this.onStepUpRequired &&
      !headers.has("X-Gesang-Step-Up")
    ) {
      const cloned = response.clone();
      const bodyJson = (await cloned.json().catch(() => null)) as {
        code?: string;
        actionScope?: string;
      } | null;
      if (bodyJson?.code === "step_up_required" && typeof bodyJson.actionScope === "string") {
        const receipt = await this.onStepUpRequired(bodyJson.actionScope);
        headers.set("X-Gesang-Step-Up", receipt);
        const retryInit: RequestInit = { method, headers, credentials: "include" };
        if (body !== undefined) retryInit.body = body;
        if (options.signal !== undefined) retryInit.signal = options.signal;
        const retryResp = await this.fetchImpl(`${this.baseUrl}${path}`, retryInit);
        if (!retryResp.ok) {
          throw await buildApiError(retryResp);
        }
        return retryResp;
      }
    }
    if (!response.ok) {
      throw await buildApiError(response);
    }
    return response;
  }
}

async function buildApiError(response: Response): Promise<GesangApiError> {
  const retryAfterHeader = response.headers.get("retry-after");
  let retryAfterMs: number | undefined;
  if (retryAfterHeader && /^\d+$/.test(retryAfterHeader.trim())) {
    retryAfterMs = Number(retryAfterHeader.trim()) * 1000;
  }
  let problem: ApiProblem | undefined;
  const text = await response.text().catch(() => "");
  if (text) {
    try {
      const parsed = JSON.parse(text) as Partial<ApiProblem>;
      if (typeof parsed.code === "string" && typeof parsed.message === "string") {
        problem = { code: parsed.code, message: parsed.message };
      }
    } catch {
      // Non-JSON error body
    }
  }
  return new GesangApiError({
    status: response.status,
    code: problem?.code,
    message: problem?.message ?? (text || `HTTP ${response.status}`),
    problem,
    retryAfterMs,
    headers: response.headers,
  });
}

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const digest = await globalThis.crypto.subtle.digest("SHA-256", copy);
  const view = new Uint8Array(digest);
  let hex = "";
  for (const byte of view) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return hex;
}

function parseContentDigestSha256(headerValue: string): string | undefined {
  const match = /sha-256=:([A-Za-z0-9+/=]+):/i.exec(headerValue);
  if (!match?.[1]) return undefined;
  const binary = atob(match[1]);
  let hex = "";
  for (let i = 0; i < binary.length; i++) {
    hex += binary.charCodeAt(i).toString(16).padStart(2, "0");
  }
  return hex;
}

function parseContentDispositionFilename(headerValue: string | null): string | null {
  if (!headerValue) return null;
  const utf8Match = /filename\*=UTF-8''([^;\s]+)/i.exec(headerValue);
  if (utf8Match?.[1]) {
    try {
      return decodeURIComponent(utf8Match[1]);
    } catch {
      return utf8Match[1];
    }
  }
  const plainMatch = /filename="?([^";\n]+)"?/i.exec(headerValue);
  return plainMatch?.[1] ?? null;
}
