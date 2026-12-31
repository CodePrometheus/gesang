import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import http from "node:http";
import path from "node:path";
import readline from "node:readline";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  ArtifactIntegrityError,
  GesangApiError,
  GesangClient,
  type AgentEvent,
} from "../src/index.js";
import {
  defineIsolatedExtension,
  serveIsolatedExtension,
  validateExtensionManifest,
} from "../src/extensions.js";

const AGENT_ID = "11111111-1111-4111-8111-111111111111";
const OWNER_ID = "22222222-2222-4222-8222-222222222222";
const GRANT_ID = "33333333-3333-4333-8333-333333333333";
const REQUEST_ID = "44444444-4444-4444-8444-444444444444";
const ARTIFACT_ID = "55555555-5555-4555-8555-555555555555";
const SCHEDULE_ID = "66666666-6666-4666-8666-666666666666";
const WEBHOOK_ID = "77777777-7777-4777-8777-777777777777";

async function startMockServer() {
  const requests: Array<{ method: string; url: string; headers: http.IncomingHttpHeaders; body: string }> = [];
  const artifactBytes = Buffer.from("hello gesang artifact\n", "utf8");
  const artifactSha = createHash("sha256").update(artifactBytes).digest("hex");
  const artifactDigestB64 = createHash("sha256").update(artifactBytes).digest("base64");
  let sseAttempt = 0;

  const server = http.createServer((req, res) => {
    const url = req.url ?? "/";
    if (req.method === "GET" && url.startsWith(`/v1/agents/${AGENT_ID}/events`)) {
      sseAttempt++;
      const lastEventId = req.headers["last-event-id"];
      res.writeHead(200, {
        "Content-Type": "text/event-stream",
        "Cache-Control": "no-store",
        Connection: "keep-alive",
      });
      if (sseAttempt === 1) {
        const ev1: AgentEvent = {
          id: 1,
          kind: "snapshot",
          goalId: "goal-1",
          state: { status: "running" },
        };
        res.write(`id: 1\nevent: snapshot\ndata: ${JSON.stringify(ev1)}\n\n`);
        res.write(`: keepalive\n\n`);
        // Close to trigger client reconnect with Last-Event-ID: 1
        setTimeout(() => res.end(), 20);
      } else {
        assert.equal(lastEventId, "1");
        const ev2: AgentEvent = {
          id: 2,
          kind: "update",
          goalId: "goal-1",
          revision: 2,
          changedPaths: { status: "completed" },
        };
        const ev3: AgentEvent = {
          id: 3,
          kind: "resync_required",
          goalId: "goal-1",
        };
        res.write(`id: 2\nevent: update\ndata: ${JSON.stringify(ev2)}\n\n`);
        res.write(`id: 3\nevent: resync_required\ndata: ${JSON.stringify(ev3)}\n\n`);
        res.end();
      }
      return;
    }

    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c));
    req.on("end", () => {
      const body = Buffer.concat(chunks).toString("utf8");
      requests.push({ method: req.method ?? "GET", url, headers: req.headers, body });

      const json = (status: number, data: unknown) => {
        res.writeHead(status, { "Content-Type": "application/json", "Cache-Control": "no-store" });
        res.end(JSON.stringify(data));
      };

      if (req.method === "GET" && url === "/.well-known/gesang-configuration") {
        return json(200, {
          apiVersion: 1,
          issuer: "https://issuer.example",
          authorizationEndpoint: "https://issuer.example/authorize",
          tokenEndpoint: "https://issuer.example/token",
          clientId: "gesang-web",
          redirectUri: "http://localhost:5173/callback",
          scopes: ["openid", "profile"],
        });
      }
      if (req.method === "GET" && url === "/v1/openapi.json") {
        return json(200, { openapi: "3.1.0", paths: {} });
      }
      if (req.method === "GET" && url === "/v1/self") {
        return json(200, {
          ownerId: OWNER_ID,
          agent: { id: AGENT_ID, ownerId: OWNER_ID, engine: "chopin", createdAt: "2026-12-09T00:00:00Z" },
          grant: {
            id: GRANT_ID,
            agentId: AGENT_ID,
            purpose: "task",
            version: 1,
            mode: "full_access",
            scopes: [],
            revokedAt: null,
          },
        });
      }
      if (req.method === "PUT" && url === `/v1/agents/${AGENT_ID}/grant`) {
        const parsed = JSON.parse(body) as { mode: string; scopes: unknown[] };
        return json(200, {
          id: GRANT_ID,
          agentId: AGENT_ID,
          purpose: "task",
          version: 2,
          mode: parsed.mode,
          scopes: parsed.scopes,
          revokedAt: null,
        });
      }
      if (req.method === "DELETE" && url === `/v1/agents/${AGENT_ID}/grant/${GRANT_ID}`) {
        res.writeHead(204);
        return res.end();
      }
      if (req.method === "POST" && url === `/v1/agents/${AGENT_ID}/commands`) {
        const parsed = JSON.parse(body) as { requestId: string; command: { objective?: string } };
        if (parsed.command.objective === "conflict") {
          return json(409, { code: "conflict", message: "Conflicting request identifier payload" });
        }
        return json(202, {
          requestId: parsed.requestId,
          agentId: AGENT_ID,
          state: "pending",
          engineReceipt: null,
          problem: null,
        });
      }
      if (req.method === "GET" && url === `/v1/requests/${REQUEST_ID}`) {
        return json(200, {
          requestId: REQUEST_ID,
          agentId: AGENT_ID,
          state: "accepted",
          engineReceipt: { version: 1, requestId: REQUEST_ID, goalId: "goal-1", acceptedVersion: 1 },
          problem: null,
        });
      }
      if (req.method === "GET" && url.startsWith(`/v1/agents/${AGENT_ID}/goals?`)) {
        return json(200, {
          goals: [
            {
              goalId: "goal-1",
              conversationId: 10,
              version: 1,
              objective: "Inspect workspace",
              completionCriteria: [],
              status: "completed",
              grant: { id: GRANT_ID, version: 1 },
              createdAt: 1700000000000,
              updatedAt: 1700000005000,
            },
          ],
          cursor: { after: "goal-1" },
        });
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/goals/goal-1`) {
        return json(200, {
          goalId: "goal-1",
          conversationId: 10,
          version: 1,
          objective: "Inspect workspace",
          completionCriteria: [],
          status: "completed",
          grant: { id: GRANT_ID, version: 1 },
          createdAt: 1700000000000,
          updatedAt: 1700000005000,
        });
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/goals/goal-1/conversation`) {
        return json(200, {
          view: {
            conversation: { id: 10 },
            entries: [
              {
                id: 1,
                conversationId: 10,
                kind: "user",
                model: null,
                data: { text: "Inspect workspace" },
              },
            ],
            docs: {},
          },
          mode: "full",
          name: "Inspect workspace",
          submissions: {},
          running: null,
        });
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/goals/goal-1/artifacts`) {
        return json(200, {
          artifacts: [
            {
              artifactId: ARTIFACT_ID,
              goalId: "goal-1",
              operationId: REQUEST_ID,
              name: "report.txt",
              sha256: artifactSha,
              sizeBytes: artifactBytes.length,
            },
          ],
        });
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/goals/goal-1/artifacts/${ARTIFACT_ID}`) {
        res.writeHead(200, {
          "Content-Type": "text/plain; charset=utf-8",
          "Content-Digest": `sha-256=:${artifactDigestB64}:`,
          "Content-Disposition": "attachment; filename*=UTF-8''report.txt",
        });
        return res.end(artifactBytes);
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/models`) {
        return json(200, {
          models: [
            {
              provider: "openai",
              modelId: "gpt-5",
              name: "GPT-5",
              contextWindow: 128000,
              images: true,
              thinkingLevels: ["low", "medium", "high"],
            },
          ],
          current: { provider: "openai", modelId: "gpt-5" },
        });
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/model-settings`) {
        return json(200, {
          providers: [],
          credentials: [],
          models: [],
          execution: { provider: "openai", modelId: "gpt-5" },
          review: null,
        });
      }
      if (req.method === "PUT" && url === `/v1/agents/${AGENT_ID}/model-settings`) {
        res.writeHead(204);
        return res.end();
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/rsi/standing`) {
        return json(200, {
          version: 3,
          inUse: 2,
          archived: 1,
          kinds: 4,
          recurring: 1,
          shelved: 0,
          corrections: 1,
          held: 1,
          spentUsd: 1.25,
          weeklyBudgetUsd: 10,
        });
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/rsi/changes`) {
        return json(200, [
          {
            id: "chg-1",
            added: "2026-12-09T00:00:00Z",
            kind: "prompt",
            archived: false,
            text: "Prefer concise summaries",
          },
        ]);
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/rsi/held`) {
        return json(200, [
          {
            id: "held-1",
            failure: "Timeout on large log",
            kind: "tool",
            skill: null,
            text: "Cap log tail to 200 lines",
            prediction: "Reduces latency",
            reasons: ["hold_for_review enabled"],
          },
        ]);
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/rsi/corrections`) {
        return json(200, [
          { key: "prefer-rg", sessions: 3, examples: ["Use rg instead of grep"] },
        ]);
      }
      if (
        req.method === "POST" &&
        (url === `/v1/agents/${AGENT_ID}/rsi/undo` ||
          url === `/v1/agents/${AGENT_ID}/rsi/held/held-1/decide` ||
          url === `/v1/agents/${AGENT_ID}/rsi/corrections/prefer-rg/answer`)
      ) {
        res.writeHead(204);
        return res.end();
      }
      if (
        (req.method === "GET" || req.method === "PUT") &&
        url === `/v1/agents/${AGENT_ID}/rsi/settings`
      ) {
        return json(200, {
          weeklyBudgetUsd: 15,
          regularModel: "openai/gpt-5-mini",
          strongModel: "openai/gpt-5",
          holdForReview: true,
        });
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/schedules`) {
        return json(200, [
          {
            id: SCHEDULE_ID,
            agentId: AGENT_ID,
            ownerId: OWNER_ID,
            name: "nightly-check",
            spec: { kind: "cron", expression: "0 2 * * *" },
            authorization: { kind: "grant", id: GRANT_ID, version: 1 },
            payload: { kind: "goal.submit" },
            enabled: true,
            nextFireAt: "2026-12-10T02:00:00Z",
            lastFiredAt: null,
            lastRequestId: null,
            fireCount: 0,
            createdAt: "2026-12-09T00:00:00Z",
            updatedAt: "2026-12-09T00:00:00Z",
          },
        ]);
      }
      if (req.method === "POST" && url === `/v1/agents/${AGENT_ID}/schedules`) {
        return json(201, {
          id: SCHEDULE_ID,
          agentId: AGENT_ID,
          ownerId: OWNER_ID,
          name: "nightly-check",
          spec: { kind: "cron", expression: "0 2 * * *" },
          authorization: { kind: "grant", id: GRANT_ID, version: 1 },
          payload: { kind: "goal.submit" },
          enabled: true,
          nextFireAt: "2026-12-10T02:00:00Z",
          lastFiredAt: null,
          lastRequestId: null,
          fireCount: 0,
          createdAt: "2026-12-09T00:00:00Z",
          updatedAt: "2026-12-09T00:00:00Z",
        });
      }
      if (req.method === "DELETE" && url === `/v1/agents/${AGENT_ID}/schedules/${SCHEDULE_ID}`) {
        res.writeHead(204);
        return res.end();
      }
      if (req.method === "GET" && url === `/v1/agents/${AGENT_ID}/webhooks`) {
        return json(200, [
          {
            id: WEBHOOK_ID,
            agentId: AGENT_ID,
            ownerId: OWNER_ID,
            name: "github-pr",
            filter: { headers: { "x-github-event": "pull_request" }, jsonRules: [] },
            authorization: { kind: "grant", id: GRANT_ID, version: 1 },
            payload: { kind: "goal.submit" },
            enabled: true,
            createdAt: "2026-12-09T00:00:00Z",
            updatedAt: "2026-12-09T00:00:00Z",
          },
        ]);
      }
      if (req.method === "POST" && url === `/v1/agents/${AGENT_ID}/webhooks`) {
        return json(201, {
          id: WEBHOOK_ID,
          agentId: AGENT_ID,
          ownerId: OWNER_ID,
          name: "github-pr",
          filter: { headers: { "x-github-event": "pull_request" }, jsonRules: [] },
          authorization: { kind: "grant", id: GRANT_ID, version: 1 },
          payload: { kind: "goal.submit" },
          enabled: true,
          createdAt: "2026-12-09T00:00:00Z",
          updatedAt: "2026-12-09T00:00:00Z",
        });
      }
      if (req.method === "DELETE" && url === `/v1/agents/${AGENT_ID}/webhooks/${WEBHOOK_ID}`) {
        res.writeHead(204);
        return res.end();
      }

      json(404, { code: "not_found", message: `Unhandled ${req.method} ${url}` });
    });
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address();
  assert(addr && typeof addr === "object");
  return {
    baseUrl: `http://127.0.0.1:${addr.port}`,
    artifactSha,
    requests,
    close: () => new Promise<void>((resolve, reject) => server.close((e) => (e ? reject(e) : resolve()))),
  };
}

test("GesangClient exercises all OpenAPI endpoints, SHA-256 verification, 409 conflicts, and SSE Last-Event-ID", async () => {
  const srv = await startMockServer();
  try {
    const client = new GesangClient({
      baseUrl: srv.baseUrl,
      token: async () => "test-bearer-token",
    });

    const cfg = await client.configuration();
    assert.equal(cfg.apiVersion, 1);
    const spec = await client.openapi();
    assert.equal(spec.openapi, "3.1.0");

    const session = await client.self();
    assert.equal(session.agent.id, AGENT_ID);

    const grant = await client.putGrant(AGENT_ID, { mode: "ask", scopes: [] });
    assert.equal(grant.version, 2);
    await client.deleteGrant(AGENT_ID, GRANT_ID);

    const receipt = await client.submitCommand(AGENT_ID, {
      requestId: REQUEST_ID,
      authorization: { kind: "grant", id: GRANT_ID, version: 1 },
      command: {
        kind: "goal.submit",
        objective: "Inspect workspace",
        completionCriteria: [],
        grant: { id: GRANT_ID, version: 1 },
      },
    });
    assert.equal(receipt.state, "pending");

    await assert.rejects(
      () =>
        client.submitCommand(AGENT_ID, {
          requestId: REQUEST_ID,
          authorization: { kind: "owner" },
          command: {
            kind: "goal.submit",
            objective: "conflict",
            completionCriteria: [],
            grant: { id: GRANT_ID, version: 1 },
          },
        }),
      (err: unknown) => err instanceof GesangApiError && err.isConflict && err.status === 409,
    );

    const polled = await client.requestStatus(REQUEST_ID);
    assert.equal(polled.state, "accepted");

    const page = await client.listGoals(AGENT_ID, { limit: 20, cursor: { after: "goal-0" } });
    assert.equal(page.goals.length, 1);
    const goal = await client.getGoal(AGENT_ID, "goal-1");
    assert.equal(goal.status, "completed");
    const conv = await client.getConversation(AGENT_ID, "goal-1");
    assert.equal(conv.view.entries.length, 1);

    const artifacts = await client.listArtifacts(AGENT_ID, "goal-1");
    assert.equal(artifacts.artifacts[0]?.sha256, srv.artifactSha);

    const downloaded = await client.downloadArtifact(AGENT_ID, "goal-1", ARTIFACT_ID, {
      expectedSha256: srv.artifactSha,
    });
    assert.equal(downloaded.filename, "report.txt");
    assert.equal(downloaded.sha256, srv.artifactSha);

    await assert.rejects(
      () =>
        client.downloadArtifact(AGENT_ID, "goal-1", ARTIFACT_ID, {
          expectedSha256: "0".repeat(64),
        }),
      (err: unknown) => err instanceof ArtifactIntegrityError,
    );

    const resyncEvents: AgentEvent[] = [];
    const seenEvents: AgentEvent[] = [];
    const ac = new AbortController();
    for await (const ev of client.streamEvents(AGENT_ID, {
      goalId: "goal-1",
      reconnectDelayMs: 10,
      maxReconnectAttempts: 3,
      signal: ac.signal,
      onResyncRequired: (ev) => {
        resyncEvents.push(ev);
        ac.abort();
      },
    })) {
      seenEvents.push(ev);
    }
    assert.deepEqual(
      seenEvents.map((e) => [e.id, e.kind]),
      [
        [1, "snapshot"],
        [2, "update"],
        [3, "resync_required"],
      ],
    );
    assert.equal(resyncEvents.length, 1);

    const models = await client.models(AGENT_ID);
    assert.equal(models.models[0]?.modelId, "gpt-5");
    const modelSettings = await client.modelSettings(AGENT_ID);
    assert.equal(modelSettings.execution?.modelId, "gpt-5");
    await client.updateModelSettings(AGENT_ID, { action: "set", provider: "openai", key: "sk-test" });

    const standing = await client.rsiStanding(AGENT_ID);
    assert.equal(standing.inUse, 2);
    assert.equal((await client.rsiChanges(AGENT_ID)).length, 1);
    assert.equal((await client.rsiHeld(AGENT_ID)).length, 1);
    assert.equal((await client.rsiCorrections(AGENT_ID)).length, 1);
    await client.rsiUndo(AGENT_ID, "chg-1");
    await client.rsiDecideHeld(AGENT_ID, "held-1", true);
    await client.rsiAnswerCorrection(AGENT_ID, "prefer-rg", true);
    assert.equal((await client.rsiSettings(AGENT_ID)).holdForReview, true);
    assert.equal(
      (await client.updateRsiSettings(AGENT_ID, { weeklyBudgetUsd: 15 })).weeklyBudgetUsd,
      15,
    );

    const schedules = await client.listSchedules(AGENT_ID);
    assert.equal(schedules[0]?.name, "nightly-check");
    await client.createSchedule(AGENT_ID, {
      name: "nightly-check",
      spec: { kind: "cron", expression: "0 2 * * *" },
      authorization: { kind: "grant", id: GRANT_ID, version: 1 },
      payload: { kind: "goal.submit" },
    });
    await client.deleteSchedule(AGENT_ID, SCHEDULE_ID);

    const webhooks = await client.listWebhooks(AGENT_ID);
    assert.equal(webhooks[0]?.name, "github-pr");
    await client.createWebhook(AGENT_ID, {
      name: "github-pr",
      secret: "whsec_test",
      authorization: { kind: "grant", id: GRANT_ID, version: 1 },
      payload: { kind: "goal.submit" },
    });
    await client.deleteWebhook(AGENT_ID, WEBHOOK_ID);
  } finally {
    await srv.close();
  }
});

test("validateExtensionManifest enforces dual-track invariants", () => {
  const validTrusted = validateExtensionManifest({
    id: "gesang.trusted.rsi",
    name: "RSI Extension",
    version: "1.2.0",
    track: "trusted_pi_durable",
    capabilities: ["tasks", "hooks", "docs"],
    permissions: { scopes: [{ capability: "rsi.loop", resource: "*" }], allowHostSecrets: true },
    digest: `sha256:${"a".repeat(64)}`,
    incremental: "durable_signal",
    entrypoint: "./rsi.js",
  });
  assert.equal(validTrusted.valid, true);

  const invalidIsolated = validateExtensionManifest({
    id: "Bad Id!",
    name: "",
    version: "not-semver",
    track: "isolated_out_of_process",
    capabilities: [],
    permissions: { scopes: [], allowHostSecrets: true },
    digest: "md5:1234",
    incremental: "stateless",
    entrypoint: "./worker.js",
  });
  assert.equal(invalidIsolated.valid, false);
  assert.ok(invalidIsolated.errors.length >= 5);
});

test("serveIsolatedExtension works over real stdio child_process with schema validation and secret isolation", async () => {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const workerPath = path.join(here, "extension-worker.js");

  // Launch worker with HOST_MASTER_SECRET stripped from child env (secret isolation)
  const child = spawn(process.execPath, [workerPath], {
    stdio: ["pipe", "pipe", "pipe"],
    env: { PATH: process.env.PATH ?? "" },
  });

  const rl = readline.createInterface({ input: child.stdout });
  const lines: string[] = [];
  const waiters: Array<(line: string) => void> = [];
  rl.on("line", (line) => {
    const waiter = waiters.shift();
    if (waiter) waiter(line);
    else lines.push(line);
  });
  const nextJson = async () => {
    const line =
      lines.shift() ??
      (await new Promise<string>((resolve) => waiters.push(resolve)));
    return JSON.parse(line) as Record<string, unknown>;
  };

  try {
    child.stdin.write(`${JSON.stringify({ id: 1, method: "manifest" })}\n`);
    const manifestRes = await nextJson();
    assert.equal(manifestRes.ok, true);
    assert.equal((manifestRes.result as { id: string }).id, "gesang.test.echo");

    child.stdin.write(
      `${JSON.stringify({
        id: 2,
        method: "tools/call",
        params: {
          name: "echo",
          agentId: AGENT_ID,
          credentials: { SCOPED_API_TOKEN: "scoped-123" },
          arguments: { text: "hello", emit: true },
        },
      })}\n`,
    );
    const triggerFrame = await nextJson();
    assert.equal(triggerFrame.type, "trigger");
    assert.equal(triggerFrame.event, "echo.triggered");

    const callRes = await nextJson();
    assert.equal(callRes.ok, true);
    assert.deepEqual(callRes.result, {
      echoed: "hello",
      agentId: AGENT_ID,
      hasScopedToken: true,
      hasMasterSecret: false,
    });

    // Schema validation error
    child.stdin.write(
      `${JSON.stringify({
        id: 3,
        method: "tools/call",
        params: { name: "echo", arguments: { text: "" } },
      })}\n`,
    );
    const invalidRes = await nextJson();
    assert.equal(invalidRes.ok, false);
    assert.equal((invalidRes.error as { code: string }).code, "invalid_arguments");

    // Structured ExtensionToolError mapping
    child.stdin.write(
      `${JSON.stringify({
        id: 4,
        method: "tools/call",
        params: { name: "echo", arguments: { text: "boom" } },
      })}\n`,
    );
    const boomRes = await nextJson();
    assert.equal(boomRes.ok, false);
    assert.deepEqual(boomRes.error, {
      code: "rate_limited",
      message: "Upstream busy",
      retryable: true,
    });
  } finally {
    rl.close();
    child.kill("SIGTERM");
    await new Promise<void>((resolve) => child.once("exit", () => resolve()));
  }
});

test("serveIsolatedExtension also works over HTTP transport", async () => {
  const ext = defineIsolatedExtension({
    manifest: {
      id: "gesang.test.http",
      name: "HTTP Ext",
      version: "0.1.0",
      track: "isolated_out_of_process",
      capabilities: ["tools"],
      permissions: { scopes: [{ capability: "tool.ping", resource: "*" }] },
      digest: `sha256:${"b".repeat(64)}`,
      incremental: "stateless",
      entrypoint: "http://127.0.0.1",
    },
    tools: [
      {
        name: "add",
        description: "Add two numbers",
        inputSchema: {
          type: "object",
          required: ["a", "b"],
          properties: { a: { type: "number" }, b: { type: "number" } },
        },
        handler: ({ a, b }: { a: number; b: number }) => ({ sum: a + b }),
      },
    ],
  });
  const handle = await serveIsolatedExtension(ext, { transport: "http" });
  try {
    assert(handle.url);
    const res = await fetch(`${handle.url}/rpc`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        id: "req-1",
        method: "tools/call",
        params: { name: "add", arguments: { a: 2, b: 3 } },
      }),
    });
    assert.equal(res.status, 200);
    const body = (await res.json()) as { ok: boolean; result: { sum: number } };
    assert.equal(body.ok, true);
    assert.equal(body.result.sum, 5);
  } finally {
    await handle.close();
  }
});

test("parseSseFrames handles split CRLF and chunked multi-byte UTF-8 cleanly", async () => {
  const { parseSseFrames } = await import("../src/sse.js");
  const encoder = new TextEncoder();
  const payload = "id: 42\r\nevent: update\r\ndata: {\"msg\":\"h\u00e9llo gesang \u2713 \ud83d\ude80\"}\r\n\r\n";
  const rawBytes = encoder.encode(payload);
  // Find the first '\r' byte and split right between '\r' and '\n',
  // and also split inside the multi-byte emoji sequence.
  const firstCr = rawBytes.indexOf(0x0d);
  const emojiStart = rawBytes.indexOf(0xf0);
  const chunks = [
    rawBytes.subarray(0, firstCr + 1), // ends with '\r'
    rawBytes.subarray(firstCr + 1, emojiStart + 2), // starts with '\n', splits UTF-8
    rawBytes.subarray(emojiStart + 2),
  ];

  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(chunk);
      }
      controller.close();
    },
  });

  const frames = [];
  for await (const frame of parseSseFrames(stream)) {
    frames.push(frame);
  }
  assert.equal(frames.length, 1);
  assert.equal(frames[0]?.id, "42");
  assert.equal(frames[0]?.event, "update");
  assert.equal(frames[0]?.data, '{"msg":"h\u00e9llo gesang \u2713 \ud83d\ude80"}');
});

test("validateExtensionManifest rejects array permissions and invalid networkHosts", () => {
  const res = validateExtensionManifest({
    id: "gesang.test.invalid-perms",
    name: "Invalid Perms",
    version: "1.0.0",
    track: "isolated_out_of_process",
    capabilities: ["tools"],
    permissions: [],
    digest: `sha256:${"c".repeat(64)}`,
    incremental: "stateless",
    entrypoint: "./worker.js",
  });
  assert.equal(res.valid, false);
  if (!res.valid) {
    assert.ok(res.errors.some((e) => e.includes("permissions must be an object")));
  }

  const badHosts = validateExtensionManifest({
    id: "gesang.test.bad-hosts",
    name: "Bad Hosts",
    version: "1.0.0",
    track: "isolated_out_of_process",
    capabilities: ["tools"],
    permissions: {
      scopes: [{ capability: "net", resource: "*" }],
      networkHosts: [""],
    },
    digest: `sha256:${"d".repeat(64)}`,
    incremental: "stateless",
    entrypoint: "./worker.js",
  });
  assert.equal(badHosts.valid, false);
  if (!badHosts.valid) {
    assert.ok(badHosts.errors.some((e) => e.includes("networkHosts")));
  }
});

test("multi-host hub, memory, lineage, and resolveDecision (200 vs 202) APIs", async () => {
  const seen: Array<{ method: string; url: string; body: unknown }> = [];
  const fakeFetch: typeof globalThis.fetch = async (input, init) => {
    const url = typeof input === "string" ? input : input.toString();
    const method = init?.method ?? "GET";
    const body = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
    seen.push({ method, url, body });

    if (url.endsWith("/v1/nodes")) {
      return new Response(
        JSON.stringify([
          {
            nodeId: "n1",
            ownerId: "o1",
            name: "mac-studio",
            os: "macos",
            status: "online",
            tags: ["dev"],
            capabilities: ["workspace_chat"],
            version: "0.1.0",
            createdAt: "2026-01-01T00:00:00Z",
            activeSessionCount: 2,
          },
        ]),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    }
    if (url.endsWith("/v1/nodes/enrollments")) {
      return new Response(
        JSON.stringify({
          enrollmentId: "e1",
          enrollmentToken: "tok_once",
          name: "linux-box",
          tags: ["linux"],
          expiresAt: "2026-01-01T01:00:00Z",
        }),
        { status: 201, headers: { "Content-Type": "application/json" } },
      );
    }
    if (url.endsWith("/v1/decisions/d-freeze/resolve")) {
      return new Response(
        JSON.stringify({
          decisionId: "d-freeze",
          ownerId: "o1",
          nodeId: "n1",
          nodeName: "mac-studio",
          sessionId: "s1",
          kind: "approval_freeze",
          status: "resolved",
          title: "Freeze rule",
          summary: "Approve",
          detail: {},
          options: [],
          allowFreeText: false,
          createdAt: "2026-01-01T00:00:00Z",
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    }
    if (url.endsWith("/v1/decisions/d-perm/resolve")) {
      return new Response(
        JSON.stringify({
          commandId: "cmd-1",
          requestId: (body as { requestId: string }).requestId,
          nodeId: "n1",
          sessionId: "s1",
          status: "dispatched",
        }),
        { status: 202, headers: { "Content-Type": "application/json" } },
      );
    }
    if (url.endsWith("/v1/memory?status=approved&category=rule")) {
      return new Response(JSON.stringify([]), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    if (url.includes("/v1/memory/search?")) {
      return new Response(JSON.stringify([]), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    if (url.endsWith("/v1/lineage")) {
      return new Response(JSON.stringify([]), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    if (url.endsWith("/v1/lineage/doc-1/sync-parent")) {
      return new Response(
        JSON.stringify({
          docId: "doc-1",
          ownerId: "o1",
          kind: "spec",
          slug: "hub-spec",
          title: "Hub Spec",
          bodyMarkdown: "# Spec",
          status: "draft",
          revision: 2,
          contentSha256: "abc",
          validAt: "2026-01-01T00:00:00Z",
          createdAt: "2026-01-01T00:00:00Z",
          updatedAt: "2026-01-01T00:00:00Z",
          drifted: false,
          driftReasons: [],
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    }
    return new Response("not found", { status: 404 });
  };

  const client = new GesangClient({
    baseUrl: "http://127.0.0.1:8787",
    token: "test-token",
    fetch: fakeFetch,
  });

  const nodes = await client.listNodes();
  assert.equal(nodes.length, 1);
  assert.equal(nodes[0]?.name, "mac-studio");

  const enrollment = await client.createNodeEnrollment({ name: "linux-box", tags: ["linux"] });
  assert.equal(enrollment.enrollmentToken, "tok_once");

  const settled = await client.resolveDecision("d-freeze", { approved: true });
  assert.equal(settled.kind, "settled");
  assert.equal(settled.card.status, "resolved");

  const dispatched = await client.resolveDecision("d-perm", { optionId: "allow" });
  assert.equal(dispatched.kind, "dispatched");
  assert.equal(dispatched.accepted.status, "dispatched");

  await client.listMemories({ status: "approved", category: "rule" });
  await client.searchMemories("dco", 10);
  await client.listLineageDocs();
  const synced = await client.syncLineageParent("doc-1", 1);
  assert.equal(synced.revision, 2);
  assert.equal(synced.drifted, false);
});

test("streamHubEvents resumes Last-Event-ID and invokes onReset callback", async () => {
  const seenHeaders: Array<string | null> = [];
  let call = 0;
  let resetSeen = false;
  const controller = new AbortController();

  const fakeFetch: typeof globalThis.fetch = async (_input, init) => {
    const hdrs = new Headers(init?.headers);
    seenHeaders.push(hdrs.get("Last-Event-ID"));
    call++;
    const encoder = new TextEncoder();
    const payload =
      call === 1
        ? `id: boot1:1\nevent: decision.created\ndata: {"id":"boot1:1","kind":"decision.created","nodeId":"n1","data":{"decisionId":"d1"}}\n\n`
        : `event: reset\ndata: {"reason":"resync_required","bootId":"boot2"}\n\n`;
    return new Response(
      new ReadableStream<Uint8Array>({
        start(stream) {
          stream.enqueue(encoder.encode(payload));
          stream.close();
        },
      }),
      { status: 200, headers: { "Content-Type": "text/event-stream" } },
    );
  };

  const client = new GesangClient({
    baseUrl: "http://127.0.0.1:8787",
    token: "test-token",
    fetch: fakeFetch,
  });

  const events = [];
  for await (const ev of client.streamHubEvents({
    lastEventId: "boot1:0",
    signal: controller.signal,
    reconnectDelayMs: 5,
    maxReconnectAttempts: 2,
    onReset: () => {
      resetSeen = true;
      controller.abort();
    },
  })) {
    events.push(ev);
  }

  assert.equal(seenHeaders[0], "boot1:0");
  assert.equal(seenHeaders[1], "boot1:1");
  assert.equal(resetSeen, true);
  assert.equal(events.length, 2);
  assert.equal(events[0]?.kind, "decision.created");
  assert.equal(events[1]?.kind, "reset");
});

test("streamHubEvents omits Authorization header and sends credentials include for cookie sessions", async () => {
  let seenAuth: string | null = "UNSET";
  let seenCredentials: RequestCredentials | undefined;
  const controller = new AbortController();

  const fakeFetch: typeof globalThis.fetch = async (_input, init) => {
    const hdrs = new Headers(init?.headers);
    seenAuth = hdrs.get("Authorization");
    seenCredentials = init?.credentials;
    const encoder = new TextEncoder();
    const payload = `id: boot1:1\nevent: node.updated\ndata: {"id":"boot1:1","kind":"node.updated","nodeId":"n1","data":{"nodeId":"n1"}}\n\n`;
    return new Response(
      new ReadableStream<Uint8Array>({
        start(stream) {
          stream.enqueue(encoder.encode(payload));
          stream.close();
        },
      }),
      { status: 200, headers: { "Content-Type": "text/event-stream" } },
    );
  };

  const client = new GesangClient({
    baseUrl: "http://127.0.0.1:8787",
    token: "",
    fetch: fakeFetch,
  });

  const events = [];
  for await (const ev of client.streamHubEvents({
    signal: controller.signal,
    reconnect: false,
  })) {
    events.push(ev);
    controller.abort();
  }

  assert.equal(seenAuth, null);
  assert.equal(seenCredentials, "include");
  assert.equal(events.length, 1);
  assert.equal(events[0]?.kind, "node.updated");
});
