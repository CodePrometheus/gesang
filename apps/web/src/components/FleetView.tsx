import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type {
  GesangClient,
  NodeEnrollmentResponse,
  NodeRecord,
  RemoteSessionMessageView,
  RemoteSessionView,
  SessionAdapter,
} from "@gesang/sdk";
import { formatRelativeTime } from "../state/storage.js";
import { MarkdownContent } from "./MarkdownContent.js";

interface FleetViewProps {
  client: GesangClient;
  baseUrl: string;
  nodes: NodeRecord[];
  sessions: RemoteSessionView[];
  onRefresh: () => Promise<void>;
  onAnnounce: (message: string) => void;
  sduiSlot?: ReactNode;
}

function adapterLabel(adapter: SessionAdapter | string, runtime?: string | null): string {
  const base = (() => {
    switch (adapter) {
      case "workspace_chat":
      case "orca_chat":
        return "Workspace Chat";
      case "terminal_session":
      case "orca_terminal":
        return "Terminal Session";
      case "cli_agent":
      case "claude_linux":
        return "CLI Agent";
      case "cloud_sandbox":
      case "cloud_chopin":
        return "Cloud Sandbox";
      default:
        return adapter;
    }
  })();
  return runtime && runtime.trim().length > 0 ? `${base} · ${runtime.trim()}` : base;
}

function supportedAdaptersForNode(node?: NodeRecord): { value: SessionAdapter; label: string }[] {
  const caps = new Set(node?.capabilities ?? []);
  const options: { value: SessionAdapter; label: string }[] = [];
  if (caps.has("workspace_chat") || caps.has("orca_chat")) {
    options.push({ value: "workspace_chat", label: "Workspace Chat" });
  }
  if (caps.has("terminal_session") || caps.has("orca_terminal")) {
    options.push({ value: "terminal_session", label: "Terminal Session" });
  }
  if (
    caps.has("cli_agent") ||
    caps.has("lifecycle_hooks") ||
    caps.has("claude_hooks") ||
    options.length === 0
  ) {
    options.push({ value: "cli_agent", label: "CLI Agent" });
  }
  return options;
}

function detectedRuntimesForNode(node?: NodeRecord): string[] {
  return (node?.capabilities ?? [])
    .filter((c) => c.startsWith("runtime:"))
    .map((c) => c.slice("runtime:".length))
    .filter(Boolean);
}

function sessionStatusLabel(status: RemoteSessionView["status"]): string {
  switch (status) {
    case "working":
      return "Working";
    case "needs_decision":
      return "Needs decision";
    case "done":
      return "Done";
    case "failed":
      return "Failed";
    case "idle":
      return "Idle";
  }
}

function summarizeToolEntry(role: string, text: string): string {
  const trimmed = text.trim();
  const toolMatch = /^\[tool:\s*([^\s(\]]+)(?:\s*\(([^)]+)\))?\]$/i.exec(trimmed);
  if (toolMatch) {
    const toolName = toolMatch[1] ?? "tool";
    const state = (toolMatch[2] ?? "").toLowerCase();
    if (state === "completed" || state === "done" || state === "ok") {
      return `${toolName} executed`;
    }
    if (state === "running" || state === "pending") {
      return `${toolName} running`;
    }
    if (state === "failed" || state === "error") {
      return `${toolName} failed`;
    }
    return `Tool: ${toolName}`;
  }
  if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
    return role === "tool" ? "Command output" : "System notice";
  }
  const firstLine = (trimmed.split("\n")[0] ?? "").trim();
  if (!firstLine) {
    return role === "tool" ? "Tool executed" : "System notice";
  }
  return firstLine.length > 90 ? `${firstLine.slice(0, 90)}...` : firstLine;
}

function sessionDotClass(status: RemoteSessionView["status"]): string {
  switch (status) {
    case "working":
      return "status-dot info";
    case "needs_decision":
      return "status-dot warn";
    case "done":
      return "status-dot ok";
    case "failed":
      return "status-dot err";
    case "idle":
      return "status-dot";
  }
}

export function FleetView({
  client,
  baseUrl,
  nodes,
  sessions,
  onRefresh,
  onAnnounce,
  sduiSlot,
}: FleetViewProps) {
  const [filter, setFilter] = useState<string>("all");
  const [collapsedNodes, setCollapsedNodes] = useState<Record<string, boolean>>({});
  const [selectedKey, setSelectedKey] = useState<{ nodeId: string; sessionId: string } | null>(
    null,
  );
  const [messages, setMessages] = useState<RemoteSessionMessageView[]>([]);
  const [loadingMessages, setLoadingMessages] = useState(false);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [messageError, setMessageError] = useState<string | null>(null);
  const [sentNotice, setSentNotice] = useState<string | null>(null);

  const [spawnOpen, setSpawnOpen] = useState(false);
  const [enrollOpen, setEnrollOpen] = useState(false);
  const transcriptScrollRef = useRef<HTMLDivElement>(null);

  const allTags = useMemo(() => {
    const set = new Set<string>();
    for (const node of nodes) {
      for (const tag of node.tags) {
        if (tag.trim()) set.add(tag.trim());
      }
    }
    return Array.from(set).sort();
  }, [nodes]);

  const filteredNodes = useMemo(() => {
    return nodes.filter((node) => {
      if (filter === "all") return true;
      if (filter === "online") return node.status === "online";
      return node.tags.includes(filter);
    });
  }, [nodes, filter]);

  const selectedSession = useMemo(() => {
    if (!selectedKey) return null;
    return (
      sessions.find(
        (s) => s.nodeId === selectedKey.nodeId && s.sessionId === selectedKey.sessionId,
      ) ?? null
    );
  }, [sessions, selectedKey]);

  const selectedNode = useMemo(() => {
    if (!selectedSession) return null;
    return nodes.find((n) => n.nodeId === selectedSession.nodeId) ?? null;
  }, [nodes, selectedSession]);

  async function loadMessages(nodeId: string, sessionId: string) {
    setLoadingMessages(true);
    setMessageError(null);
    try {
      const list = await client.fetchRemoteMessages(nodeId, sessionId, 40);
      setMessages(list);
    } catch (err) {
      setMessageError(err instanceof Error ? err.message : "Failed to load session transcript.");
    } finally {
      setLoadingMessages(false);
    }
  }

  useEffect(() => {
    if (!selectedKey) {
      setMessages([]);
      return;
    }
    void loadMessages(selectedKey.nodeId, selectedKey.sessionId);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedKey?.nodeId, selectedKey?.sessionId]);

  useEffect(() => {
    if (loadingMessages || !transcriptScrollRef.current) return;
    const el = transcriptScrollRef.current;
    el.scrollTop = el.scrollHeight;
  }, [messages, loadingMessages, selectedKey?.nodeId, selectedKey?.sessionId]);

  async function handleSend() {
    if (!selectedKey || !draft.trim() || sending) return;
    setSending(true);
    setMessageError(null);
    setSentNotice(null);
    try {
      await client.sendRemoteMessage(selectedKey.nodeId, selectedKey.sessionId, draft.trim());
      setDraft("");
      setSentNotice("Message dispatched to host.");
      onAnnounce("Remote message dispatched.");
      await loadMessages(selectedKey.nodeId, selectedKey.sessionId);
    } catch (err) {
      setMessageError(err instanceof Error ? err.message : "Failed to send message.");
    } finally {
      setSending(false);
    }
  }

  return (
    <div className="view-container flush">
      {sduiSlot}
      <div className={selectedSession ? "split-pane mobile-detail-open" : "split-pane"}>
        <aside className="split-list" aria-label="Connected hosts and sessions">
          <div className="split-list-header">
            <div className="row-between">
              <h1 className="modal-title">Fleet</h1>
              <div className="row-gap">
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => setEnrollOpen(true)}
                >
                  Enroll host
                </button>
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  onClick={() => setSpawnOpen(true)}
                  disabled={!nodes.some((n) => n.status === "online")}
                >
                  New session
                </button>
              </div>
            </div>
            <div className="chip-row" role="group" aria-label="Filter hosts">
              <button
                type="button"
                className={filter === "all" ? "chip active" : "chip"}
                onClick={() => setFilter("all")}
              >
                All ({nodes.length})
              </button>
              <button
                type="button"
                className={filter === "online" ? "chip active" : "chip"}
                onClick={() => setFilter("online")}
              >
                Online ({nodes.filter((n) => n.status === "online").length})
              </button>
              {allTags.map((tag) => (
                <button
                  key={tag}
                  type="button"
                  className={filter === tag ? "chip active" : "chip"}
                  onClick={() => setFilter(tag)}
                >
                  {tag}
                </button>
              ))}
            </div>
          </div>

          <div className="split-list-scroll">
            {filteredNodes.length === 0 ? (
              <div className="empty-state">
                <h3>No hosts match this filter</h3>
                <p className="text-xs">
                  Enroll a macOS or Linux machine with gesang-node to see live sessions here.
                </p>
              </div>
            ) : (
              filteredNodes.map((node) => {
                const nodeSessions = sessions.filter((s) => s.nodeId === node.nodeId);
                const collapsed = Boolean(collapsedNodes[node.nodeId]);
                return (
                  <section key={node.nodeId} className="host-card">
                    <button
                      type="button"
                      className="host-header"
                      aria-expanded={!collapsed}
                      onClick={() =>
                        setCollapsedNodes((prev) => ({
                          ...prev,
                          [node.nodeId]: !collapsed,
                        }))
                      }
                    >
                      <span className="row-gap">
                        <span
                          className={
                            node.status === "online" ? "status-dot ok" : "status-dot"
                          }
                        />
                        <span>{node.name}</span>
                      </span>
                      <span className="muted text-xs tabular">
                        {node.os === "macos" ? "macOS" : "Linux"} · v{node.version} ·{" "}
                        {nodeSessions.length}
                      </span>
                    </button>

                    {!collapsed &&
                      (nodeSessions.length === 0 ? (
                        <div className="session-row muted text-xs">
                          No active sessions reported on this host.
                        </div>
                      ) : (
                        nodeSessions.map((sess) => {
                          const isSelected =
                            selectedKey?.nodeId === sess.nodeId &&
                            selectedKey?.sessionId === sess.sessionId;
                          return (
                            <button
                              key={`${sess.nodeId}:${sess.sessionId}`}
                              type="button"
                              className={isSelected ? "session-row selected" : "session-row"}
                              onClick={() => {
                                setSentNotice(null);
                                setSelectedKey({
                                  nodeId: sess.nodeId,
                                  sessionId: sess.sessionId,
                                });
                              }}
                            >
                              <span className="session-row-top">
                                <span className="inline-title">
                                  <span className={sessionDotClass(sess.status)} />
                                  <span className="font-medium truncate">{sess.title}</span>
                                </span>
                                {sess.pendingDecisionCount > 0 && (
                                  <span className="tag tag-warn tabular">
                                    {sess.pendingDecisionCount}
                                  </span>
                                )}
                              </span>
                              <span className="muted text-xs truncate">
                                {adapterLabel(sess.adapter, sess.runtime)} · {sessionStatusLabel(sess.status)} ·{" "}
                                <span className="mono">{sess.workspace}</span>
                                {sess.branch ? ` (${sess.branch})` : ""} ·{" "}
                                <span className="tabular">
                                  {formatRelativeTime(sess.updatedAt)}
                                </span>
                              </span>
                            </button>
                          );
                        })
                      ))}
                  </section>
                );
              })
            )}
          </div>
        </aside>

        <section className="split-detail" aria-label="Remote session detail">
          {!selectedSession ? (
            <div className="empty-state">
              <h2>Select a remote session</h2>
              <p className="text-sm">
                Choose any session on the left to inspect its transcript and send instructions, or
                launch a new session in an allowlisted workspace.
              </p>
            </div>
          ) : (
            <>
              <header className="split-detail-header">
                <div>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm mobile-only mb-2"
                    onClick={() => setSelectedKey(null)}
                  >
                    Back to Fleet
                  </button>
                  <h2>{selectedSession.title}</h2>
                  <p className="muted text-xs mt-2">
                    <span className={sessionDotClass(selectedSession.status)} />{" "}
                    {sessionStatusLabel(selectedSession.status)} · {selectedSession.nodeName} ·{" "}
                    {adapterLabel(selectedSession.adapter, selectedSession.runtime)} ·{" "}
                    <span className="mono">{selectedSession.workspace}</span>
                    {selectedSession.branch ? ` (${selectedSession.branch})` : ""}
                  </p>
                </div>
                <div className="row-gap">
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() =>
                      void loadMessages(selectedSession.nodeId, selectedSession.sessionId)
                    }
                    disabled={loadingMessages}
                  >
                    {loadingMessages ? "Loading..." : "Refresh messages"}
                  </button>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    onClick={() => void onRefresh()}
                  >
                    Refresh fleet
                  </button>
                </div>
              </header>

              <div className="split-detail-scroll" ref={transcriptScrollRef}>
                {selectedNode?.status === "offline" && (
                  <div className="callout callout-warn">
                    This host is currently offline. Messages cannot be fetched or delivered until
                    its outbound tunnel reconnects.
                  </div>
                )}
                {messageError && (
                  <div className="callout callout-err" role="alert">
                    {messageError}
                  </div>
                )}
                {sentNotice && (
                  <div className="callout text-ok" aria-live="polite">
                    {sentNotice}
                  </div>
                )}
                {messages.length === 0 && !loadingMessages ? (
                  <div className="empty-state">
                    <h3>No messages yet</h3>
                    <p className="text-xs">Send a message below to continue this session.</p>
                  </div>
                ) : (
                  messages.map((msg) => {
                    const role =
                      msg.role === "user"
                        ? "user"
                        : msg.role === "tool" || msg.role === "system"
                          ? msg.role
                          : "assistant";
                    if (role === "tool" || role === "system") {
                      const summary = summarizeToolEntry(role, msg.text);
                      return (
                        <details key={msg.id} className="transcript-disclosure">
                          <summary>
                            <span className="font-medium">{summary}</span>
                            {msg.createdAt ? ` · ${formatRelativeTime(msg.createdAt)}` : ""}
                          </summary>
                          <pre>{msg.text}</pre>
                        </details>
                      );
                    }
                    return (
                      <article key={msg.id} className={`msg-card ${role}`}>
                        <div className="muted text-xs mb-2">
                          <span className="font-medium">
                            {role === "user" ? "You" : "Assistant"}
                          </span>
                          {msg.createdAt ? ` · ${formatRelativeTime(msg.createdAt)}` : ""}
                        </div>
                        <MarkdownContent text={msg.text} />
                      </article>
                    );
                  })
                )}
              </div>

              <form
                className="composer"
                onSubmit={(e) => {
                  e.preventDefault();
                  void handleSend();
                }}
              >
                <label htmlFor="remote-composer" className="visually-hidden">
                  Message to {selectedSession.title}
                </label>
                <textarea
                  id="remote-composer"
                  className="textarea"
                  placeholder="Send a message to this remote session... (Cmd/Ctrl+Enter)"
                  value={draft}
                  disabled={sending || selectedNode?.status === "offline"}
                  onChange={(e) => setDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                      e.preventDefault();
                      void handleSend();
                    }
                  }}
                />
                <button
                  type="submit"
                  className="btn btn-primary"
                  disabled={!draft.trim() || sending || selectedNode?.status === "offline"}
                >
                  {sending ? "Sending..." : "Send"}
                </button>
              </form>
            </>
          )}
        </section>
      </div>

      <SpawnSessionDialog
        open={spawnOpen}
        client={client}
        nodes={nodes.filter((n) => n.status === "online")}
        onClose={() => setSpawnOpen(false)}
        onSpawned={async () => {
          setSpawnOpen(false);
          onAnnounce("New remote session launch requested.");
          await onRefresh();
        }}
      />

      <EnrollNodeDialog
        open={enrollOpen}
        client={client}
        baseUrl={baseUrl}
        onClose={() => setEnrollOpen(false)}
      />
    </div>
  );
}

function SpawnSessionDialog({
  open,
  client,
  nodes,
  onClose,
  onSpawned,
}: {
  open: boolean;
  client: GesangClient;
  nodes: NodeRecord[];
  onClose: () => void;
  onSpawned: () => Promise<void>;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [nodeId, setNodeId] = useState("");
  const [adapter, setAdapter] = useState<SessionAdapter>("cli_agent");
  const [runtime, setRuntime] = useState("");
  const [workspace, setWorkspace] = useState("");
  const [title, setTitle] = useState("");
  const [prompt, setPrompt] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  const selectedNode = useMemo(
    () => nodes.find((n) => n.nodeId === nodeId) ?? nodes[0],
    [nodes, nodeId],
  );
  const adapterOptions = useMemo(
    () => supportedAdaptersForNode(selectedNode),
    [selectedNode],
  );
  const runtimeSuggestions = useMemo(
    () => detectedRuntimesForNode(selectedNode),
    [selectedNode],
  );

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (open && !dialog.open) {
      const first = nodes[0];
      setNodeId(first?.nodeId ?? "");
      const opts = supportedAdaptersForNode(first);
      if (opts[0]) setAdapter(opts[0].value);
      setError(null);
      dialog.showModal();
    } else if (!open && dialog.open) {
      dialog.close();
    }
  }, [open, nodes]);

  useEffect(() => {
    if (!adapterOptions.some((o) => o.value === adapter) && adapterOptions[0]) {
      setAdapter(adapterOptions[0].value);
    }
  }, [adapterOptions, adapter]);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    const handleClose = () => {
      dialog.returnValue = "";
      onClose();
    };
    dialog.addEventListener("close", handleClose);
    return () => dialog.removeEventListener("close", handleClose);
  }, [onClose]);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!nodeId || !workspace.trim() || !prompt.trim()) return;
    setSubmitting(true);
    setError(null);
    try {
      await client.spawnRemoteSession(nodeId, {
        adapter,
        ...(runtime.trim() ? { runtime: runtime.trim() } : {}),
        workspace: workspace.trim(),
        prompt: prompt.trim(),
        ...(title.trim() ? { title: title.trim() } : {}),
      });
      setRuntime("");
      setWorkspace("");
      setTitle("");
      setPrompt("");
      await onSpawned();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to launch session.");
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <dialog ref={ref} className="modal-dialog" aria-labelledby="spawn-dialog-title">
      <h2 id="spawn-dialog-title" className="modal-title">
        New remote session
      </h2>
      {error && (
        <div className="callout callout-err mb-2" role="alert">
          {error}
        </div>
      )}
      <form className="dialog-form" onSubmit={(e) => void handleSubmit(e)}>
        <div className="field">
          <label htmlFor="spawn-node">Target host</label>
          <select
            id="spawn-node"
            className="select"
            value={nodeId}
            onChange={(e) => setNodeId(e.target.value)}
            required
            autoFocus
          >
            {nodes.map((n) => (
              <option key={n.nodeId} value={n.nodeId}>
                {n.name} ({n.os})
              </option>
            ))}
          </select>
        </div>
        <div className="field">
          <label htmlFor="spawn-adapter">Adapter</label>
          <select
            id="spawn-adapter"
            className="select"
            value={adapter}
            onChange={(e) => setAdapter(e.target.value as SessionAdapter)}
          >
            {adapterOptions.map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>
        </div>
        <div className="field">
          <label htmlFor="spawn-runtime">Agent runtime (optional)</label>
          <input
            id="spawn-runtime"
            type="text"
            className="input"
            placeholder={
              runtimeSuggestions.length > 0
                ? runtimeSuggestions.join(", ")
                : "e.g. claude, codex, gemini"
            }
            value={runtime}
            onChange={(e) => setRuntime(e.target.value)}
          />
        </div>
        <div className="field">
          <label htmlFor="spawn-workspace">Workspace path (must match host allowlist)</label>
          <input
            id="spawn-workspace"
            type="text"
            className="input mono"
            placeholder="my-project"
            value={workspace}
            onChange={(e) => setWorkspace(e.target.value)}
            required
          />
        </div>
        <div className="field">
          <label htmlFor="spawn-title">Session title (optional)</label>
          <input
            id="spawn-title"
            type="text"
            className="input"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
          />
        </div>
        <div className="field">
          <label htmlFor="spawn-prompt">Initial prompt</label>
          <textarea
            id="spawn-prompt"
            className="textarea"
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            required
          />
        </div>
        <div className="dialog-actions">
          <button type="button" className="btn" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="btn btn-primary" disabled={submitting}>
            {submitting ? "Launching..." : "Launch"}
          </button>
        </div>
      </form>
    </dialog>
  );
}

function EnrollNodeDialog({
  open,
  client,
  baseUrl,
  onClose,
}: {
  open: boolean;
  client: GesangClient;
  baseUrl: string;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [name, setName] = useState("");
  const [tagsText, setTagsText] = useState("");
  const [result, setResult] = useState<NodeEnrollmentResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (open && !dialog.open) {
      setResult(null);
      setError(null);
      setCopied(false);
      dialog.showModal();
    } else if (!open && dialog.open) {
      dialog.close();
    }
  }, [open]);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    const handleClose = () => {
      dialog.returnValue = "";
      onClose();
    };
    dialog.addEventListener("close", handleClose);
    return () => dialog.removeEventListener("close", handleClose);
  }, [onClose]);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!name.trim()) return;
    setSubmitting(true);
    setError(null);
    try {
      const tags = tagsText
        .split(",")
        .map((t) => t.trim())
        .filter(Boolean);
      const issued = await client.createNodeEnrollment({ name: name.trim(), tags });
      setResult(issued);
      setName("");
      setTagsText("");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create enrollment token.");
    } finally {
      setSubmitting(false);
    }
  }

  const enrollCommand = result
    ? `gesang-node enroll --hub ${baseUrl || window.location.origin} --token ${result.enrollmentToken} --name ${result.name} --os linux`
    : "";

  return (
    <dialog ref={ref} className="modal-dialog" aria-labelledby="enroll-dialog-title">
      <h2 id="enroll-dialog-title" className="modal-title">
        Enroll host
      </h2>
      {error && (
        <div className="callout callout-err mb-2" role="alert">
          {error}
        </div>
      )}
      {!result ? (
        <form className="dialog-form" onSubmit={(e) => void handleSubmit(e)}>
          <div className="field">
            <label htmlFor="enroll-name">Host name</label>
            <input
              id="enroll-name"
              type="text"
              className="input"
              placeholder="dev-workstation"
              value={name}
              onChange={(e) => setName(e.target.value)}
              required
              autoFocus
            />
          </div>
          <div className="field">
            <label htmlFor="enroll-tags">Tags (comma-separated, optional)</label>
            <input
              id="enroll-tags"
              type="text"
              className="input"
              placeholder="linux, gpu"
              value={tagsText}
              onChange={(e) => setTagsText(e.target.value)}
            />
          </div>
          <div className="dialog-actions">
            <button type="button" className="btn" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? "Generating..." : "Create token"}
            </button>
          </div>
        </form>
      ) : (
        <div className="dialog-form">
          <div className="callout callout-warn">
            This one-time enrollment token is shown once and never stored in plaintext. Copy and
            run the command below on your target machine before it expires.
          </div>
          <pre className="code-block">{enrollCommand}</pre>
          <p className="muted text-xs">Replace --os linux with --os macos on macOS hosts.</p>
          <div className="dialog-actions">
            <button
              type="button"
              className="btn"
              onClick={() => {
                void navigator.clipboard.writeText(enrollCommand).then(() => setCopied(true));
              }}
            >
              {copied ? "Copied" : "Copy command"}
            </button>
            <button type="button" className="btn btn-primary" onClick={onClose} autoFocus>
              Done
            </button>
          </div>
        </div>
      )}
    </dialog>
  );
}
