import { GesangApiError, SseProtocolError } from "./errors.js";
import type { AgentEvent, AgentEventKind, HubSseEvent, HubSseEventKind } from "./types.js";

export interface SseFrame {
  id: string | undefined;
  event: string | undefined;
  data: string;
}

export interface StreamEventsOptions {
  lastEventId?: string | number | undefined;
  goalId?: string | undefined;
  conversationId?: number | undefined;
  signal?: AbortSignal | undefined;
  reconnect?: boolean | undefined;
  reconnectDelayMs?: number | undefined;
  maxReconnectAttempts?: number | undefined;
  onResyncRequired?: ((event: AgentEvent) => void | Promise<void>) | undefined;
  onError?: ((error: unknown) => void) | undefined;
}

export interface StreamHubEventsOptions {
  lastEventId?: string | undefined;
  signal?: AbortSignal | undefined;
  reconnect?: boolean | undefined;
  reconnectDelayMs?: number | undefined;
  maxReconnectAttempts?: number | undefined;
  onOpen?: (() => void) | undefined;
  onReset?: ((event: HubSseEvent) => void | Promise<void>) | undefined;
  onError?: ((error: unknown) => void) | undefined;
}

/**
 * Incremental Server-Sent Events parser supporting LF, CRLF, CR, comments, and multi-line `data:`.
 */
export async function* parseSseFrames(
  body: ReadableStream<Uint8Array>,
  signal?: AbortSignal,
): AsyncGenerator<SseFrame> {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  let eventName: string | undefined;
  let eventId: string | undefined;
  let dataLines: string[] = [];

  const flush = (): SseFrame | undefined => {
    if (dataLines.length === 0 && eventName === undefined && eventId === undefined) {
      return undefined;
    }
    const frame: SseFrame = {
      id: eventId,
      event: eventName,
      data: dataLines.join("\n"),
    };
    eventName = undefined;
    eventId = undefined;
    dataLines = [];
    return frame;
  };

  const processLine = (rawLine: string): SseFrame | undefined => {
    const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    if (line === "") {
      return flush();
    }
    if (line.startsWith(":")) {
      return undefined;
    }
    const colonIndex = line.indexOf(":");
    const field = colonIndex === -1 ? line : line.slice(0, colonIndex);
    let value = colonIndex === -1 ? "" : line.slice(colonIndex + 1);
    if (value.startsWith(" ")) {
      value = value.slice(1);
    }
    switch (field) {
      case "event":
        eventName = value;
        break;
      case "id":
        if (!value.includes("\0")) {
          eventId = value;
        }
        break;
      case "data":
        dataLines.push(value);
        break;
      default:
        break;
    }
    return undefined;
  };

  try {
    while (true) {
      if (signal?.aborted) {
        return;
      }
      const { value, done } = await reader.read();
      if (done) {
        break;
      }
      buffer += decoder.decode(value, { stream: true });
      let start = 0;
      for (let i = 0; i < buffer.length; i++) {
        const ch = buffer[i];
        if (ch === "\n") {
          const line = buffer.slice(start, i);
          const frame = processLine(line);
          if (frame) yield frame;
          start = i + 1;
        } else if (ch === "\r") {
          // If '\r' is at the very end of the chunk, wait for the next chunk or EOF
          // so a split '\r\n' is not mistaken for two separate line endings.
          if (i + 1 >= buffer.length) {
            break;
          }
          const line = buffer.slice(start, i);
          const frame = processLine(line);
          if (frame) yield frame;
          if (buffer[i + 1] === "\n") {
            i++;
          }
          start = i + 1;
        }
      }
      buffer = buffer.slice(start);
    }
    buffer += decoder.decode();
    if (buffer.length > 0) {
      let start = 0;
      for (let i = 0; i < buffer.length; i++) {
        const ch = buffer[i];
        if (ch === "\n" || ch === "\r") {
          const line = buffer.slice(start, i);
          const frame = processLine(line);
          if (frame) yield frame;
          if (ch === "\r" && buffer[i + 1] === "\n") {
            i++;
          }
          start = i + 1;
        }
      }
      const rem = buffer.slice(start);
      if (rem.length > 0) {
        const frame = processLine(rem);
        if (frame) yield frame;
      }
    }
    const trailing = flush();
    if (trailing && trailing.data.length > 0) {
      yield trailing;
    }
  } finally {
    await reader.cancel().catch(() => undefined);
  }
}

export function decodeAgentEventFrame(frame: SseFrame): AgentEvent {
  if (!frame.data) {
    throw new SseProtocolError("SSE frame missing data payload");
  }
  let parsed: Record<string, unknown>;
  try {
    parsed = JSON.parse(frame.data) as Record<string, unknown>;
  } catch (err) {
    throw new SseProtocolError(`Invalid SSE JSON payload: ${(err as Error).message}`);
  }
  const idFromFrame =
    frame.id !== undefined && /^\d+$/.test(frame.id) ? Number(frame.id) : undefined;
  const id = typeof parsed.id === "number" ? parsed.id : (idFromFrame ?? 0);
  const kind = (typeof parsed.kind === "string" ? parsed.kind : frame.event) as
    | AgentEventKind
    | undefined;
  if (kind !== "snapshot" && kind !== "update" && kind !== "resync_required") {
    throw new SseProtocolError(`Unsupported SSE event kind: ${String(kind)}`);
  }
  return {
    ...(parsed as unknown as AgentEvent),
    id,
    kind,
  };
}

const HUB_EVENT_KINDS = new Set<HubSseEventKind>([
  "node.updated",
  "session.updated",
  "decision.created",
  "decision.updated",
  "command.updated",
  "reset",
]);

export function decodeHubEventFrame(frame: SseFrame): HubSseEvent {
  if (!frame.data) {
    throw new SseProtocolError("Hub SSE frame missing data payload");
  }
  let parsed: Record<string, unknown>;
  try {
    parsed = JSON.parse(frame.data) as Record<string, unknown>;
  } catch (err) {
    throw new SseProtocolError(`Invalid Hub SSE JSON payload: ${(err as Error).message}`);
  }
  const eventName = frame.event === "reset" ? "reset" : undefined;
  const rawKind =
    eventName ?? (typeof parsed.kind === "string" ? parsed.kind : frame.event);
  if (typeof rawKind !== "string" || !HUB_EVENT_KINDS.has(rawKind as HubSseEventKind)) {
    throw new SseProtocolError(`Unsupported Hub SSE event kind: ${String(rawKind)}`);
  }
  const id =
    rawKind === "reset"
      ? ""
      : typeof parsed.id === "string"
        ? parsed.id
        : (frame.id ?? "");
  const nodeId = typeof parsed.nodeId === "string" ? parsed.nodeId : null;
  const data = rawKind === "reset" ? parsed : parsed.data;
  return {
    id,
    kind: rawKind as HubSseEventKind,
    nodeId,
    data,
  };
}

export function isNonRetryableSseError(error: unknown): boolean {
  if (error instanceof GesangApiError) {
    return error.status === 400 || error.status === 401 || error.status === 403 || error.status === 404;
  }
  return false;
}

export async function sleepWithSignal(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted || ms <= 0) return;
  await new Promise<void>((resolve) => {
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}
