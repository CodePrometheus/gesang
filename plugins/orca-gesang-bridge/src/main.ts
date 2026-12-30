import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";

interface HookEndpoint {
  port: number;
  token: string;
}

export interface AgentStatusChangedEvent {
  workspaceId: string | null;
  workspaceListId?: string;
  paneKey: string;
  terminalId?: string;
  title?: string;
  state: string;
  receivedAt?: number;
  mainAgent?: unknown;
  sessionId?: string;
}

interface OrcaPluginContext {
  events: {
    on(
      eventName: "agent.status.changed",
      listener: (event: AgentStatusChangedEvent) => void,
    ): { dispose(): void };
  };
}

function endpointPath(): string {
  const xdg = process.env.XDG_STATE_HOME?.trim();
  const base = xdg ? join(xdg, "gesang-node") : join(homedir(), ".local", "state", "gesang-node");
  return join(base, "hook-endpoint.json");
}

async function readEndpoint(): Promise<HookEndpoint | null> {
  try {
    const raw = await readFile(endpointPath(), "utf8");
    const parsed = JSON.parse(raw) as Partial<HookEndpoint>;
    if (
      typeof parsed.port === "number" &&
      Number.isInteger(parsed.port) &&
      parsed.port >= 1 &&
      parsed.port <= 65535 &&
      typeof parsed.token === "string" &&
      parsed.token.length > 0
    ) {
      return { port: parsed.port, token: parsed.token };
    }
    return null;
  } catch {
    return null;
  }
}

export async function onAgentStatusChanged(event: AgentStatusChangedEvent): Promise<void> {
  const endpoint = await readEndpoint();
  if (!endpoint) {
    return;
  }
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 1000);
  try {
    await fetch(`http://127.0.0.1:${endpoint.port}/hook/orca/status`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-gesang-hook-token": endpoint.token,
      },
      body: "{}",
      signal: controller.signal,
    });
  } catch {
    // Silently ignore errors when gesang-node is stopped or unreachable.
  } finally {
    clearTimeout(timer);
  }
}

export default function activate(orca: OrcaPluginContext): () => void {
  const sub = orca.events.on("agent.status.changed", (event) => {
    void onAgentStatusChanged(event);
  });
  return () => sub.dispose();
}
