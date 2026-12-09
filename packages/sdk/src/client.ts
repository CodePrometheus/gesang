import { ArtifactIntegrityError, GesangApiError } from "./errors.js";
import {
  decodeAgentEventFrame,
  isNonRetryableSseError,
  parseSseFrames,
  sleepWithSignal,
  type StreamEventsOptions,
} from "./sse.js";
import type {
  AgentEvent,
  ApiProblem,
  CommandReceipt,
  CommandSubmission,
  ConversationState,
  CorrectionKind,
  GoalArtifactsResponse,
  GoalCommand,
  GoalPage,
  GoalSnapshot,
  Grant,
  GrantSelection,
  HeldChange,
  LoopChange,
  LoopSettings,
  LoopSettingsPatch,
  LoopStanding,
  ModelChoices,
  ModelSettingsSnapshot,
  ModelSettingsUpdate,
  PublishedArtifact,
  Schedule,
  ScheduleDefinition,
  ServerConfiguration,
  SessionSnapshot,
  WebhookTrigger,
  WebhookTriggerDefinition,
} from "./types.js";

export type TokenProvider = string | (() => string | Promise<string>);

export interface GesangClientOptions {
  baseUrl: string;
  token?: TokenProvider | undefined;
  fetch?: typeof globalThis.fetch | undefined;
  headers?: Record<string, string> | undefined;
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

  constructor(options: GesangClientOptions) {
    this.baseUrl = options.baseUrl.replace(/\/+$/, "");
    this.tokenProvider = options.token;
    this.fetchImpl = options.fetch ?? globalThis.fetch.bind(globalThis);
    this.defaultHeaders = { ...(options.headers ?? {}) };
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
      if (token) {
        headers.set("Authorization", `Bearer ${token}`);
      }
    }
    let body: string | undefined;
    if (options.body !== undefined) {
      headers.set("Content-Type", "application/json");
      body = JSON.stringify(options.body);
    }
    const init: RequestInit = { method, headers };
    if (body !== undefined) init.body = body;
    if (options.signal !== undefined) init.signal = options.signal;

    const response = await this.fetchImpl(`${this.baseUrl}${path}`, init);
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
