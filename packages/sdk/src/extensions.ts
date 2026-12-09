import type { CapabilityScope } from "./types.js";

export type ExtensionTrack = "trusted_pi_durable" | "isolated_out_of_process";

export type ExtensionCapability =
  | "tools"
  | "hooks"
  | "tasks"
  | "docs"
  | "sections"
  | "triggers"
  | "channels"
  | "mcp";

export type IncrementalBehavior = "stateless" | "checkpointed" | "durable_signal";

export interface ExtensionPermissions {
  scopes: CapabilityScope[];
  networkHosts?: string[] | undefined;
  readOnlyWorkspace?: boolean | undefined;
  allowHostSecrets?: boolean | undefined;
}

export interface GesangExtensionManifest {
  id: string;
  name: string;
  version: string;
  track: ExtensionTrack;
  capabilities: ExtensionCapability[];
  permissions: ExtensionPermissions;
  digest: string;
  incremental: IncrementalBehavior;
  entrypoint: string;
  description?: string | undefined;
}

export type ManifestValidationResult =
  | { valid: true; manifest: GesangExtensionManifest }
  | { valid: false; errors: string[] };

const VALID_CAPABILITIES = new Set<ExtensionCapability>([
  "tools",
  "hooks",
  "tasks",
  "docs",
  "sections",
  "triggers",
  "channels",
  "mcp",
]);

const VALID_INCREMENTAL = new Set<IncrementalBehavior>([
  "stateless",
  "checkpointed",
  "durable_signal",
]);

const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;
const ID_RE = /^[a-z0-9][a-z0-9._-]{1,63}$/;
const SHA256_DIGEST_RE = /^sha256:[a-f0-9]{64}$/;

/**
 * Validates a dual-track Gesang extension manifest against track and capability invariants.
 */
export function validateExtensionManifest(
  input: unknown,
): ManifestValidationResult {
  const errors: string[] = [];
  if (!input || typeof input !== "object" || Array.isArray(input)) {
    return { valid: false, errors: ["Manifest must be a non-null object"] };
  }
  const m = input as Partial<GesangExtensionManifest>;

  if (typeof m.id !== "string" || !ID_RE.test(m.id)) {
    errors.push("id must match ^[a-z0-9][a-z0-9._-]{1,63}$");
  }
  if (typeof m.name !== "string" || m.name.trim().length === 0) {
    errors.push("name must be a non-empty string");
  }
  if (typeof m.version !== "string" || !SEMVER_RE.test(m.version)) {
    errors.push("version must be a valid semantic version string");
  }
  if (m.track !== "trusted_pi_durable" && m.track !== "isolated_out_of_process") {
    errors.push("track must be 'trusted_pi_durable' or 'isolated_out_of_process'");
  }
  if (!Array.isArray(m.capabilities) || m.capabilities.length === 0) {
    errors.push("capabilities must be a non-empty array");
  } else {
    for (const cap of m.capabilities) {
      if (!VALID_CAPABILITIES.has(cap)) {
        errors.push(`unsupported capability: ${String(cap)}`);
      }
    }
  }
  if (typeof m.digest !== "string" || !SHA256_DIGEST_RE.test(m.digest)) {
    errors.push("digest must be formatted as 'sha256:<64-lowercase-hex>'");
  }
  if (!m.incremental || !VALID_INCREMENTAL.has(m.incremental)) {
    errors.push("incremental must be 'stateless', 'checkpointed', or 'durable_signal'");
  }
  if (typeof m.entrypoint !== "string" || m.entrypoint.trim().length === 0) {
    errors.push("entrypoint must be a non-empty string");
  }
  if (!m.permissions || typeof m.permissions !== "object" || Array.isArray(m.permissions)) {
    errors.push("permissions must be an object");
  } else {
    if (!Array.isArray(m.permissions.scopes)) {
      errors.push("permissions.scopes must be an array");
    } else {
      for (const scope of m.permissions.scopes) {
        if (
          !scope ||
          typeof scope.capability !== "string" ||
          !scope.capability.trim() ||
          typeof scope.resource !== "string" ||
          !scope.resource.trim()
        ) {
          errors.push("each permission scope must have non-empty capability and resource");
        }
      }
    }
    if (m.permissions.networkHosts !== undefined) {
      if (
        !Array.isArray(m.permissions.networkHosts) ||
        m.permissions.networkHosts.some((h) => typeof h !== "string" || !h.trim())
      ) {
        errors.push("permissions.networkHosts must be an array of non-empty strings");
      }
    }
    if (
      m.permissions.readOnlyWorkspace !== undefined &&
      typeof m.permissions.readOnlyWorkspace !== "boolean"
    ) {
      errors.push("permissions.readOnlyWorkspace must be a boolean");
    }
    if (
      m.permissions.allowHostSecrets !== undefined &&
      typeof m.permissions.allowHostSecrets !== "boolean"
    ) {
      errors.push("permissions.allowHostSecrets must be a boolean");
    }
    if (m.track === "isolated_out_of_process" && m.permissions.allowHostSecrets === true) {
      errors.push("isolated_out_of_process extensions cannot set permissions.allowHostSecrets=true");
    }
  }

  if (errors.length > 0) {
    return { valid: false, errors };
  }
  return { valid: true, manifest: m as GesangExtensionManifest };
}

export interface JsonSchemaProperty {
  type?: "string" | "number" | "integer" | "boolean" | "object" | "array";
  description?: string;
  enum?: readonly unknown[];
  minLength?: number;
  minimum?: number;
  maximum?: number;
}

export interface ToolInputSchema {
  type: "object";
  properties?: Record<string, JsonSchemaProperty>;
  required?: readonly string[];
  additionalProperties?: boolean;
}

export interface IsolatedToolContext {
  requestId: string;
  agentId: string;
  credentials: Readonly<Record<string, string>>;
  emitTrigger: (event: string, payload: unknown) => Promise<void>;
}

export interface IsolatedToolDefinition<TInput = Record<string, unknown>, TOutput = unknown> {
  name: string;
  description: string;
  inputSchema: ToolInputSchema;
  handler(input: TInput, context: IsolatedToolContext): Promise<TOutput> | TOutput;
}

export interface IsolatedTriggerHandler {
  name: string;
  description?: string | undefined;
  handler: (payload: unknown, context: IsolatedToolContext) => Promise<unknown> | unknown;
}

export interface IsolatedExtensionSpec {
  manifest: GesangExtensionManifest;
  tools?: readonly IsolatedToolDefinition<Record<string, unknown>, unknown>[] | undefined;
  triggers?: readonly IsolatedTriggerHandler[] | undefined;
}

export interface IsolatedExtension {
  readonly manifest: GesangExtensionManifest;
  readonly tools: ReadonlyMap<string, IsolatedToolDefinition<Record<string, unknown>, unknown>>;
  readonly triggers: ReadonlyMap<string, IsolatedTriggerHandler>;
  invokeTool(
    name: string,
    input: unknown,
    context: Omit<IsolatedToolContext, "emitTrigger"> & {
      emitTrigger?: ((event: string, payload: unknown) => Promise<void>) | undefined;
    },
  ): Promise<ExtensionResponse>;
  handleTrigger(
    name: string,
    payload: unknown,
    context: Omit<IsolatedToolContext, "emitTrigger"> & {
      emitTrigger?: ((event: string, payload: unknown) => Promise<void>) | undefined;
    },
  ): Promise<ExtensionResponse>;
}

export interface ExtensionErrorPayload {
  code: string;
  message: string;
  retryable: boolean;
}

export type ExtensionResponse<T = unknown> =
  | { ok: true; result: T }
  | { ok: false; error: ExtensionErrorPayload };

export class ExtensionToolError extends Error {
  readonly code: string;
  readonly retryable: boolean;

  constructor(code: string, message: string, retryable = false) {
    super(message);
    this.name = "ExtensionToolError";
    this.code = code;
    this.retryable = retryable;
  }
}

/**
 * Defines an out-of-process isolated extension with schema validation and structured error mapping.
 */
export function defineIsolatedExtension(spec: IsolatedExtensionSpec): IsolatedExtension {
  const validation = validateExtensionManifest(spec.manifest);
  if (!validation.valid) {
    throw new Error(`Invalid extension manifest: ${validation.errors.join("; ")}`);
  }
  if (validation.manifest.track !== "isolated_out_of_process") {
    throw new Error("defineIsolatedExtension requires track='isolated_out_of_process'");
  }

  const tools = new Map<string, IsolatedToolDefinition<Record<string, unknown>, unknown>>();
  for (const tool of spec.tools ?? []) {
    if (!tool.name.trim()) {
      throw new Error("Tool name must be non-empty");
    }
    if (tools.has(tool.name)) {
      throw new Error(`Duplicate tool registration: ${tool.name}`);
    }
    tools.set(tool.name, tool);
  }

  const triggers = new Map<string, IsolatedTriggerHandler>();
  for (const trigger of spec.triggers ?? []) {
    if (!trigger.name.trim()) {
      throw new Error("Trigger name must be non-empty");
    }
    if (triggers.has(trigger.name)) {
      throw new Error(`Duplicate trigger registration: ${trigger.name}`);
    }
    triggers.set(trigger.name, trigger);
  }

  const noopEmit = async () => undefined;

  return {
    manifest: validation.manifest,
    tools,
    triggers,
    async invokeTool(name, input, rawContext) {
      const tool = tools.get(name);
      if (!tool) {
        return {
          ok: false,
          error: {
            code: "tool_not_found",
            message: `Unknown tool: ${name}`,
            retryable: false,
          },
        };
      }
      const schemaError = validateToolInput(tool.inputSchema, input);
      if (schemaError) {
        return {
          ok: false,
          error: {
            code: "invalid_arguments",
            message: schemaError,
            retryable: false,
          },
        };
      }
      const context: IsolatedToolContext = {
        requestId: rawContext.requestId,
        agentId: rawContext.agentId,
        credentials: Object.freeze({ ...rawContext.credentials }),
        emitTrigger: rawContext.emitTrigger ?? noopEmit,
      };
      try {
        const result = await tool.handler(input as Record<string, unknown>, context);
        return { ok: true, result };
      } catch (err) {
        return { ok: false, error: mapExtensionError(err) };
      }
    },
    async handleTrigger(name, payload, rawContext) {
      const trigger = triggers.get(name);
      if (!trigger) {
        return {
          ok: false,
          error: {
            code: "trigger_not_found",
            message: `Unknown trigger: ${name}`,
            retryable: false,
          },
        };
      }
      const context: IsolatedToolContext = {
        requestId: rawContext.requestId,
        agentId: rawContext.agentId,
        credentials: Object.freeze({ ...rawContext.credentials }),
        emitTrigger: rawContext.emitTrigger ?? noopEmit,
      };
      try {
        const result = await trigger.handler(payload, context);
        return { ok: true, result };
      } catch (err) {
        return { ok: false, error: mapExtensionError(err) };
      }
    },
  };
}

export interface FramedExtensionRequest {
  id: string | number;
  method: "manifest" | "tools/list" | "tools/call" | "triggers/handle";
  params?: {
    name?: string;
    arguments?: unknown;
    payload?: unknown;
    requestId?: string;
    agentId?: string;
    credentials?: Record<string, string>;
  };
}

export interface FramedExtensionResponse {
  id: string | number;
  ok: boolean;
  result?: unknown;
  error?: ExtensionErrorPayload;
}

export type ServeIsolatedExtensionOptions =
  | {
      transport: "stdio";
      input?: NodeJS.ReadableStream | undefined;
      output?: NodeJS.WritableStream | undefined;
    }
  | {
      transport: "http";
      host?: string | undefined;
      port?: number | undefined;
    };

export interface ServedExtensionHandle {
  url?: string | undefined;
  close(): Promise<void>;
}

/**
 * Serves an isolated extension over NDJSON framed stdio or local HTTP.
 */
export async function serveIsolatedExtension(
  extension: IsolatedExtension,
  options: ServeIsolatedExtensionOptions = { transport: "stdio" },
): Promise<ServedExtensionHandle> {
  const dispatch = async (
    req: FramedExtensionRequest,
    emitTrigger: (event: string, payload: unknown) => Promise<void>,
  ): Promise<FramedExtensionResponse> => {
    switch (req.method) {
      case "manifest":
        return { id: req.id, ok: true, result: extension.manifest };
      case "tools/list":
        return {
          id: req.id,
          ok: true,
          result: Array.from(extension.tools.values()).map((t) => ({
            name: t.name,
            description: t.description,
            inputSchema: t.inputSchema,
          })),
        };
      case "tools/call": {
        const name = req.params?.name ?? "";
        const res = await extension.invokeTool(name, req.params?.arguments ?? {}, {
          requestId: req.params?.requestId ?? String(req.id),
          agentId: req.params?.agentId ?? "",
          credentials: req.params?.credentials ?? {},
          emitTrigger,
        });
        return res.ok
          ? { id: req.id, ok: true, result: res.result }
          : { id: req.id, ok: false, error: res.error };
      }
      case "triggers/handle": {
        const name = req.params?.name ?? "";
        const res = await extension.handleTrigger(name, req.params?.payload ?? {}, {
          requestId: req.params?.requestId ?? String(req.id),
          agentId: req.params?.agentId ?? "",
          credentials: req.params?.credentials ?? {},
          emitTrigger,
        });
        return res.ok
          ? { id: req.id, ok: true, result: res.result }
          : { id: req.id, ok: false, error: res.error };
      }
      default:
        return {
          id: req.id,
          ok: false,
          error: {
            code: "method_not_found",
            message: `Unsupported method: ${String((req as { method?: unknown }).method)}`,
            retryable: false,
          },
        };
    }
  };

  if (options.transport === "stdio") {
    const readline = await import("node:readline");
    const input = options.input ?? process.stdin;
    const output = options.output ?? process.stdout;
    const rl = readline.createInterface({ input, crlfDelay: Number.POSITIVE_INFINITY });

    const emitTrigger = async (event: string, payload: unknown) => {
      output.write(`${JSON.stringify({ type: "trigger", event, payload })}\n`);
    };

    rl.on("line", (line: string) => {
      const trimmed = line.trim();
      if (!trimmed) return;
      void (async () => {
        let parsed: FramedExtensionRequest;
        try {
          parsed = JSON.parse(trimmed) as FramedExtensionRequest;
        } catch (err) {
          output.write(
            `${JSON.stringify({
              id: null,
              ok: false,
              error: {
                code: "parse_error",
                message: (err as Error).message,
                retryable: false,
              },
            })}\n`,
          );
          return;
        }
        const response = await dispatch(parsed, emitTrigger);
        output.write(`${JSON.stringify(response)}\n`);
      })();
    });

    return {
      async close() {
        rl.close();
      },
    };
  }

  const http = await import("node:http");
  const server = http.createServer((req, res) => {
    if (req.method === "GET" && req.url === "/manifest") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify(extension.manifest));
      return;
    }
    if (req.method !== "POST" || req.url !== "/rpc") {
      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ code: "not_found", message: "Not found" }));
      return;
    }
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => chunks.push(chunk));
    req.on("end", () => {
      void (async () => {
        try {
          const parsed = JSON.parse(Buffer.concat(chunks).toString("utf8")) as FramedExtensionRequest;
          const emitted: Array<{ event: string; payload: unknown }> = [];
          const response = await dispatch(parsed, async (event, payload) => {
            emitted.push({ event, payload });
          });
          res.writeHead(response.ok ? 200 : 400, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ ...response, triggers: emitted }));
        } catch (err) {
          res.writeHead(400, { "Content-Type": "application/json" });
          res.end(
            JSON.stringify({
              id: null,
              ok: false,
              error: {
                code: "parse_error",
                message: (err as Error).message,
                retryable: false,
              },
            }),
          );
        }
      })();
    });
  });

  const host = options.host ?? "127.0.0.1";
  const port = options.port ?? 0;
  await new Promise<void>((resolve) => server.listen(port, host, resolve));
  const address = server.address();
  const actualPort = typeof address === "object" && address ? address.port : port;
  return {
    url: `http://${host}:${actualPort}`,
    async close() {
      await new Promise<void>((resolve, reject) =>
        server.close((err) => (err ? reject(err) : resolve())),
      );
    },
  };
}

function validateToolInput(schema: ToolInputSchema, input: unknown): string | undefined {
  if (!input || typeof input !== "object" || Array.isArray(input)) {
    return "Tool input must be an object";
  }
  const record = input as Record<string, unknown>;
  for (const field of schema.required ?? []) {
    if (record[field] === undefined) {
      return `Missing required argument: ${field}`;
    }
  }
  const props = schema.properties ?? {};
  if (schema.additionalProperties === false) {
    for (const key of Object.keys(record)) {
      if (!Object.hasOwn(props, key)) {
        return `Unexpected argument: ${key}`;
      }
    }
  }
  for (const [key, prop] of Object.entries(props)) {
    const val = record[key];
    if (val === undefined) continue;
    if (prop.type === "string") {
      if (typeof val !== "string") return `Argument '${key}' must be a string`;
      if (prop.minLength !== undefined && val.length < prop.minLength) {
        return `Argument '${key}' must have length >= ${prop.minLength}`;
      }
    } else if (prop.type === "number" || prop.type === "integer") {
      if (typeof val !== "number" || !Number.isFinite(val)) {
        return `Argument '${key}' must be a finite number`;
      }
      if (prop.type === "integer" && !Number.isInteger(val)) {
        return `Argument '${key}' must be an integer`;
      }
      if (prop.minimum !== undefined && val < prop.minimum) {
        return `Argument '${key}' must be >= ${prop.minimum}`;
      }
      if (prop.maximum !== undefined && val > prop.maximum) {
        return `Argument '${key}' must be <= ${prop.maximum}`;
      }
    } else if (prop.type === "boolean" && typeof val !== "boolean") {
      return `Argument '${key}' must be a boolean`;
    } else if (prop.type === "array" && !Array.isArray(val)) {
      return `Argument '${key}' must be an array`;
    } else if (prop.type === "object" && (!val || typeof val !== "object" || Array.isArray(val))) {
      return `Argument '${key}' must be an object`;
    }
    if (prop.enum && !prop.enum.includes(val)) {
      return `Argument '${key}' must be one of: ${prop.enum.join(", ")}`;
    }
  }
  return undefined;
}

function mapExtensionError(err: unknown): ExtensionErrorPayload {
  if (err instanceof ExtensionToolError) {
    return {
      code: err.code,
      message: err.message,
      retryable: err.retryable,
    };
  }
  if (err instanceof Error) {
    return {
      code: "extension_execution_failed",
      message: err.message,
      retryable: false,
    };
  }
  return {
    code: "extension_execution_failed",
    message: String(err),
    retryable: false,
  };
}
