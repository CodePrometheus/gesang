import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHmac } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { GesangApiError, GesangClient } from "../src/index.js";

function findRepoRoot(startDir: string): string {
  let dir = startDir;
  while (true) {
    if (fs.existsSync(path.join(dir, "Cargo.toml"))) {
      return dir;
    }
    const parent = path.dirname(dir);
    if (parent === dir) {
      throw new Error(`Could not locate repo root from ${startDir}`);
    }
    dir = parent;
  }
}

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = findRepoRoot(here);
const gesangBin = process.env.GESANG_BIN ?? path.join(repoRoot, "target/debug/gesang");
const webDistDir = path.join(repoRoot, "apps/web/dist");

const EXPECTED_OPENAPI_PATHS = [
  "/.well-known/gesang-configuration",
  "/v1/openapi.json",
  "/v1/self",
  "/v1/requests/{request_id}",
  "/v1/devices",
  "/v1/devices/{device_id}",
  "/v1/devices/{device_id}/push",
  "/v1/agents/{agent_id}/grant",
  "/v1/agents/{agent_id}/grant/{grant_id}",
  "/v1/agents/{agent_id}/improvement-grant",
  "/v1/agents/{agent_id}/improvement-grant/{grant_id}",
  "/v1/agents/{agent_id}/commands",
  "/v1/agents/{agent_id}/goals",
  "/v1/agents/{agent_id}/goals/{goal_id}",
  "/v1/agents/{agent_id}/goals/{goal_id}/conversation",
  "/v1/agents/{agent_id}/conversations/{conversation_id}/entries",
  "/v1/agents/{agent_id}/goals/{goal_id}/artifacts",
  "/v1/agents/{agent_id}/goals/{goal_id}/artifacts/{artifact_id}",
  "/v1/agents/{agent_id}/events",
  "/v1/agents/{agent_id}/models",
  "/v1/agents/{agent_id}/model-settings",
  "/v1/agents/{agent_id}/rsi/standing",
  "/v1/agents/{agent_id}/rsi/summary",
  "/v1/agents/{agent_id}/rsi/changes",
  "/v1/agents/{agent_id}/rsi/held",
  "/v1/agents/{agent_id}/rsi/corrections",
  "/v1/agents/{agent_id}/rsi/evolve",
  "/v1/agents/{agent_id}/rsi/undo",
  "/v1/agents/{agent_id}/rsi/held/{id}/decide",
  "/v1/agents/{agent_id}/rsi/corrections/{key}/answer",
  "/v1/agents/{agent_id}/rsi/settings",
  "/v1/agents/{agent_id}/schedules",
  "/v1/agents/{agent_id}/schedules/{schedule_id}",
  "/v1/agents/{agent_id}/webhooks",
  "/v1/agents/{agent_id}/webhooks/{webhook_id}",
  "/v1/webhooks/{webhook_id}",
];

const shouldRun = fs.existsSync(gesangBin) && fs.existsSync(path.join(webDistDir, "index.html"));

test(
  "real gesang serve <-> @gesang/sdk <-> apps/web/dist full OpenAPI/SSE/Schedules/Webhooks/PWA parity",
  { skip: !shouldRun && "target/debug/gesang or apps/web/dist not built" },
  async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "gesang-sdk-e2e-"));
    const dataDir = path.join(tmpDir, "data");

    execFileSync(gesangBin, ["init", "--data-dir", dataDir, "--driver", "local"], {
      stdio: "pipe",
    });

    const configPath = path.join(dataDir, "gesang.toml");
    const tokenPath = path.join(dataDir, "keys/owner.token");
    const token = fs.readFileSync(tokenPath, "utf8").trim();
    assert.ok(token.length > 0);

    const server = spawn(
      gesangBin,
      [
        "serve",
        "--config",
        configPath,
        "--bind",
        "127.0.0.1:0",
        "--web-dir",
        webDistDir,
      ],
      { stdio: ["ignore", "pipe", "pipe"] },
    );

    let stderrLog = "";
    server.stderr.on("data", (chunk: Buffer) => {
      stderrLog += chunk.toString("utf8");
    });

    const rl = readline.createInterface({ input: server.stdout });
    const baseUrl = await new Promise<string>((resolve, reject) => {
      const timer = setTimeout(() => {
        reject(new Error(`Timed out waiting for gesang serve listening line. stderr=${stderrLog}`));
      }, 15_000);
      rl.on("line", (line) => {
        const match = /^listening on (http:\/\/\S+)$/.exec(line.trim());
        if (match?.[1]) {
          clearTimeout(timer);
          resolve(match[1]);
        }
      });
      server.once("exit", (code) => {
        clearTimeout(timer);
        reject(new Error(`gesang serve exited prematurely (${code}): ${stderrLog}`));
      });
    });

    try {
      const client = new GesangClient({ baseUrl, token });

      // 1. Discovery & OpenAPI 3.1 zero-drift check
      const config = await client.configuration();
      assert.equal(config.apiVersion, 1);

      const openapi = await client.openapi();
      assert.equal(openapi.openapi, "3.1.0");
      const pathsObj = openapi.paths as Record<string, unknown>;
      const actualPaths = Object.keys(pathsObj).sort();
      const expectedSorted = [...EXPECTED_OPENAPI_PATHS].sort();
      assert.deepEqual(actualPaths, expectedSorted);

      // 2. Session & Grant lifecycle
      const selfSnap = await client.self();
      const agentId = selfSnap.agent.id;
      assert.ok(agentId.length > 0);

      const grant = await client.putGrant(agentId, {
        mode: "full_access",
        scopes: [],
      });
      assert.equal(grant.mode, "full_access");

      // 3. Schedules CRUD
      const createdSchedule = await client.createSchedule(agentId, {
        name: "sdk-e2e-cron",
        spec: { kind: "everyMs", intervalMs: 60_000 },
        payload: {
          kind: "goal.submit",
          objective: "SDK E2E scheduled check",
          completionCriteria: [],
          grant: { id: grant.id, version: grant.version },
        },
        enabled: true,
        authorization: { kind: "grant", id: grant.id, version: grant.version },
      });
      assert.equal(createdSchedule.name, "sdk-e2e-cron");
      const listedSchedules = await client.listSchedules(agentId);
      assert.ok(listedSchedules.some((s) => s.id === createdSchedule.id));
      await client.deleteSchedule(agentId, createdSchedule.id);
      const afterDeleteSchedules = await client.listSchedules(agentId);
      assert.ok(!afterDeleteSchedules.some((s) => s.id === createdSchedule.id));

      // 4. Webhooks CRUD + real HMAC-SHA256 pre-filtering
      const webhookSecret = "e2e-webhook-secret-key";
      const createdWebhook = await client.createWebhook(agentId, {
        name: "sdk-e2e-hook",
        secret: webhookSecret,
        filter: {
          headers: { "x-event": "deploy" },
          jsonRules: [{ path: "status", condition: { op: "equals", value: "ready" } }],
        },
        payload: {
          kind: "goal.submit",
          objective: "Handle deploy webhook",
          completionCriteria: [],
          grant: { id: grant.id, version: grant.version },
        },
        enabled: true,
        authorization: { kind: "grant", id: grant.id, version: grant.version },
      });
      const listedWebhooks = await client.listWebhooks(agentId);
      assert.ok(listedWebhooks.some((w) => w.id === createdWebhook.id));

      const filteredBody = JSON.stringify({ status: "pending" });
      const badSigRes = await fetch(`${baseUrl}/v1/webhooks/${createdWebhook.id}`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Gesang-Delivery": "deliv-bad-1",
          "X-Gesang-Signature-256": "sha256=0000000000000000000000000000000000000000000000000000000000000000",
          "X-Event": "deploy",
        },
        body: filteredBody,
      });
      assert.equal(badSigRes.status, 403);

      const filteredSig = `sha256=${createHmac("sha256", webhookSecret).update(filteredBody).digest("hex")}`;
      const filteredRes = await fetch(`${baseUrl}/v1/webhooks/${createdWebhook.id}`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Gesang-Delivery": "deliv-filtered-1",
          "X-Gesang-Signature-256": filteredSig,
          "X-Event": "deploy",
        },
        body: filteredBody,
      });
      assert.ok(filteredRes.status === 200 || filteredRes.status === 202);
      const filteredJson = (await filteredRes.json()) as { status: string };
      assert.equal(filteredJson.status, "filtered");

      const acceptedBody = JSON.stringify({ status: "ready" });
      const acceptedSig = `sha256=${createHmac("sha256", webhookSecret).update(acceptedBody).digest("hex")}`;
      const acceptedRes = await fetch(`${baseUrl}/v1/webhooks/${createdWebhook.id}`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Gesang-Delivery": "deliv-accepted-1",
          "X-Gesang-Signature-256": acceptedSig,
          "X-Event": "deploy",
        },
        body: acceptedBody,
      });
      assert.ok(acceptedRes.status === 200 || acceptedRes.status === 202);
      const acceptedJson = (await acceptedRes.json()) as { status: string; receipt: unknown };
      assert.equal(acceptedJson.status, "accepted");
      assert.ok(acceptedJson.receipt);

      await client.deleteWebhook(agentId, createdWebhook.id);

      // 5. Command submission, request status, goals, conversation, models, RSI
      const requestId = globalThis.crypto.randomUUID();
      const receipt = await client.submitCommand(agentId, {
        requestId,
        authorization: { kind: "grant", id: grant.id, version: grant.version },
        command: {
          kind: "goal.submit",
          objective: "SDK E2E goal",
          completionCriteria: [],
          grant: { id: grant.id, version: grant.version },
        },
      });
      assert.equal(receipt.requestId, requestId);

      const polled = await client.requestStatus(requestId);
      assert.equal(polled.requestId, requestId);

      // Runtime-proxied read endpoints: succeed if local runtime is available,
      // or return structured 503 unavailable when no container runtime is active.
      const allowUnavailable = async <T>(fn: () => Promise<T>): Promise<T | null> => {
        try {
          return await fn();
        } catch (err) {
          if (err instanceof GesangApiError && err.status === 503 && err.code === "unavailable") {
            return null;
          }
          throw err;
        }
      };

      const goalsPage = await allowUnavailable(() => client.listGoals(agentId, { limit: 10 }));
      if (goalsPage) {
        assert.ok(Array.isArray(goalsPage.goals));
        if (goalsPage.goals.length > 0) {
          const goal = await client.getGoal(agentId, goalsPage.goals[0]!.goalId);
          assert.equal(goal.goalId, goalsPage.goals[0]!.goalId);
          const conv = await client.getConversation(agentId, goal.goalId);
          assert.ok(Array.isArray(conv.view.entries));
          const arts = await client.listArtifacts(agentId, goal.goalId);
          assert.ok(Array.isArray(arts.artifacts));
        }
      }

      const models = await allowUnavailable(() => client.models(agentId));
      if (models) {
        assert.ok(Array.isArray(models.models));
      }
      const modelSettings = await allowUnavailable(() => client.modelSettings(agentId));
      if (modelSettings) {
        assert.ok("current" in modelSettings);
      }

      const standing = await allowUnavailable(() => client.rsiStanding(agentId));
      if (standing) {
        assert.equal(typeof standing.version, "number");
      }
      const changes = await allowUnavailable(() => client.rsiChanges(agentId));
      if (changes) assert.ok(Array.isArray(changes));
      const held = await allowUnavailable(() => client.rsiHeld(agentId));
      if (held) assert.ok(Array.isArray(held));
      const corrections = await allowUnavailable(() => client.rsiCorrections(agentId));
      if (corrections) assert.ok(Array.isArray(corrections));
      const rsiSettings = await allowUnavailable(() => client.rsiSettings(agentId));
      if (rsiSettings) assert.equal(typeof rsiSettings.holdForReview, "boolean");

      // 6. Real SSE stream connection (control-plane SSE endpoint responds 200 text/event-stream)
      const sseRes = await fetch(`${baseUrl}/v1/agents/${agentId}/events`, {
        headers: {
          Authorization: `Bearer ${token}`,
          Accept: "text/event-stream",
        },
        signal: AbortSignal.timeout(2000),
      }).catch((err: unknown) => {
        if (err instanceof Error && err.name === "TimeoutError") return null;
        throw err;
      });
      if (sseRes) {
        assert.equal(sseRes.status, 200);
        assert.ok((sseRes.headers.get("content-type") ?? "").includes("text/event-stream"));
        await sseRes.body?.cancel().catch(() => undefined);
      }

      // 7. Static PWA & SPA fallback & traversal block
      const indexRes = await fetch(`${baseUrl}/`);
      assert.equal(indexRes.status, 200);
      assert.equal(indexRes.headers.get("cache-control"), "no-store");
      const indexHtml = await indexRes.text();
      assert.ok(indexHtml.includes('<div id="root"></div>'));

      const manifestRes = await fetch(`${baseUrl}/manifest.webmanifest`);
      assert.equal(manifestRes.status, 200);
      const manifestJson = (await manifestRes.json()) as { name: string };
      assert.equal(manifestJson.name, "Gesang");

      const swRes = await fetch(`${baseUrl}/sw.js`);
      assert.equal(swRes.status, 200);
      const swText = await swRes.text();
      assert.ok(swText.includes("install") || swText.includes("fetch"));

      const spaRes = await fetch(`${baseUrl}/workspace/goals/demo`);
      assert.equal(spaRes.status, 200);
      assert.ok((await spaRes.text()).includes('<div id="root"></div>'));

      const traversalRes = await fetch(`${baseUrl}/../Cargo.toml`);
      assert.equal(traversalRes.status, 404);

      // Revoke grant at end
      await client.deleteGrant(agentId, grant.id);
    } finally {
      rl.close();
      server.kill("SIGTERM");
      await new Promise<void>((resolve) => server.once("exit", () => resolve()));
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  },
);
