import {
  ExtensionToolError,
  defineIsolatedExtension,
  serveIsolatedExtension,
} from "../src/extensions.js";

const extension = defineIsolatedExtension({
  manifest: {
    id: "gesang.test.echo",
    name: "Test Echo Extension",
    version: "1.0.0",
    track: "isolated_out_of_process",
    capabilities: ["tools", "triggers"],
    permissions: {
      scopes: [{ capability: "tool.echo", resource: "workspace" }],
      readOnlyWorkspace: true,
      allowHostSecrets: false,
    },
    digest: "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    incremental: "stateless",
    entrypoint: "dist/test/extension-worker.js",
  },
  tools: [
    {
      name: "echo",
      description: "Echoes text and reports injected scoped credential presence",
      inputSchema: {
        type: "object",
        required: ["text"],
        additionalProperties: false,
        properties: {
          text: { type: "string", minLength: 1 },
          emit: { type: "boolean" },
        },
      },
      async handler(input: { text: string; emit?: boolean }, ctx) {
        if (input.text === "boom") {
          throw new ExtensionToolError("rate_limited", "Upstream busy", true);
        }
        if (input.emit) {
          await ctx.emitTrigger("echo.triggered", { requestId: ctx.requestId, text: input.text });
        }
        return {
          echoed: input.text,
          agentId: ctx.agentId,
          hasScopedToken: Boolean(ctx.credentials.SCOPED_API_TOKEN),
          hasMasterSecret: Boolean(process.env.HOST_MASTER_SECRET),
        };
      },
    },
  ],
  triggers: [
    {
      name: "ping",
      handler(payload) {
        return { pong: true, payload };
      },
    },
  ],
});

await serveIsolatedExtension(extension, { transport: "stdio" });
