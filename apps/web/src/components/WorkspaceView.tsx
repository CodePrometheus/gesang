import type {
  ConversationState,
  GoalSnapshot,
  ModelChoice,
  PublishedArtifact,
  TranscriptEntry,
} from "@gesang/sdk";
import type { UiPermissionTier } from "../state/storage";

interface WorkspaceViewProps {
  selectedGoal: GoalSnapshot | null;
  conversation: ConversationState | null;
  artifacts: PublishedArtifact[];
  loadingDetail: boolean;
  detailError: string | null;
  onRetryDetail: () => void;
  draftText: string;
  onDraftChange: (value: string) => void;
  onSubmitDraft: () => void;
  submitting: boolean;
  onStopGoal: () => void;
  permissionTier: UiPermissionTier;
  onChangePermissionTier: (tier: UiPermissionTier) => void;
  models: ModelChoice[];
  selectedModel: string;
  onChangeModel: (modelKey: string) => void;
  onDownloadArtifact: (artifact: PublishedArtifact) => void;
  downloadingArtifactId: string | null;
  sseStatus: "idle" | "connected" | "reconnecting" | "error";
  connected: boolean;
}

export function statusTone(status: GoalSnapshot["status"]): "ok" | "warn" | "err" | "info" {
  switch (status) {
    case "completed":
      return "ok";
    case "failed":
    case "stopped":
      return "err";
    case "waiting_user":
    case "waiting_authorization":
    case "waiting_time":
    case "waiting_dependency":
    case "stopping":
      return "warn";
    case "accepted":
    case "running":
      return "info";
  }
}

export function formatGoalStatus(status: GoalSnapshot["status"]): string {
  return status.replace(/_/g, " ").replace(/^\w/, (c) => c.toUpperCase());
}

function renderEntryText(entry: TranscriptEntry): string {
  if (entry.data && typeof entry.data === "object") {
    const d = entry.data as Record<string, unknown>;
    if (typeof d.text === "string") return d.text;
    if (typeof d.message === "string") return d.message;
    if (typeof d.summary === "string") return d.summary;
    return JSON.stringify(d, null, 2);
  }
  if (Array.isArray(entry.model) && entry.model.length > 0) {
    return entry.model
      .map((item) => {
        if (item && typeof item === "object" && "text" in item && typeof (item as { text: unknown }).text === "string") {
          return (item as { text: string }).text;
        }
        return JSON.stringify(item);
      })
      .join("\n");
  }
  return entry.data ? String(entry.data) : "(empty entry)";
}

export function WorkspaceView({
  selectedGoal,
  conversation,
  artifacts,
  loadingDetail,
  detailError,
  onRetryDetail,
  draftText,
  onDraftChange,
  onSubmitDraft,
  submitting,
  onStopGoal,
  permissionTier,
  onChangePermissionTier,
  models,
  selectedModel,
  onChangeModel,
  onDownloadArtifact,
  downloadingArtifactId,
  sseStatus,
  connected,
}: WorkspaceViewProps) {
  const isGoalActive =
    selectedGoal &&
    (selectedGoal.status === "accepted" ||
      selectedGoal.status === "running" ||
      selectedGoal.status === "waiting_user" ||
      selectedGoal.status === "waiting_authorization" ||
      selectedGoal.status === "waiting_time" ||
      selectedGoal.status === "waiting_dependency");

  return (
    <div className="workspace-container">
      <div className="transcript-scroll">
        <div className="transcript-inner">
          {detailError && (
            <div className="inline-error" role="alert">
              <span>{detailError}</span>
              <button type="button" className="btn btn-sm" onClick={onRetryDetail}>
                Retry
              </button>
            </div>
          )}

          {!selectedGoal ? (
            <div className="empty-state">
              <h2 style={{ fontSize: "18px", color: "var(--text-primary)" }}>New goal</h2>
              <p style={{ maxWidth: "460px", fontSize: "13px" }}>
                Draft an objective below. Empty drafts stay local and are never persisted until you
                send your first message.
              </p>
            </div>
          ) : (
            <>
              <div className="panel">
                <div className="panel-header" style={{ marginBottom: "8px" }}>
                  <div style={{ minWidth: 0 }}>
                    <h2 style={{ fontSize: "16px" }}>{selectedGoal.objective}</h2>
                    <div className="muted mono" style={{ marginTop: "2px" }}>
                      {selectedGoal.goalId} · rev {selectedGoal.version}
                    </div>
                  </div>
                  <div style={{ display: "flex", alignItems: "center", gap: "10px", flexShrink: 0 }}>
                    <span className="status-dot-wrap">
                      <span className="status-dot" data-tone={statusTone(selectedGoal.status)} />
                      {formatGoalStatus(selectedGoal.status)}
                    </span>
                    {sseStatus !== "idle" && (
                      <span className="status-dot-wrap">
                        <span
                          className="status-dot"
                          data-tone={
                            sseStatus === "connected"
                              ? "ok"
                              : sseStatus === "reconnecting"
                                ? "warn"
                                : "err"
                          }
                        />
                        {sseStatus === "connected"
                          ? "Live stream"
                          : sseStatus === "reconnecting"
                            ? "Reconnecting"
                            : "Stream error"}
                      </span>
                    )}
                    {isGoalActive && (
                      <button
                        type="button"
                        className="btn btn-sm btn-danger"
                        onClick={onStopGoal}
                        disabled={submitting}
                      >
                        Stop
                      </button>
                    )}
                  </div>
                </div>

                {selectedGoal.waiting && (
                  <p style={{ fontSize: "13px", color: "var(--status-warn)", marginTop: "6px" }}>
                    Waiting: {selectedGoal.waiting.reason}
                  </p>
                )}

                {selectedGoal.result && (
                  <p style={{ fontSize: "13px", marginTop: "8px" }}>
                    {selectedGoal.result.summary}
                  </p>
                )}
              </div>

              {loadingDetail && !conversation ? (
                <div className="panel muted" style={{ fontSize: "13px" }}>
                  Loading conversation transcript…
                </div>
              ) : (
                (conversation?.view.entries ?? []).map((entry) => (
                  <article
                    key={entry.id}
                    className="entry-card"
                    data-role={entry.kind === "user" ? "user" : "assistant"}
                  >
                    <header className="entry-header">
                      <span>{entry.kind}</span>
                      <span className="mono">#{entry.id}</span>
                    </header>
                    <div className="entry-body">{renderEntryText(entry)}</div>
                  </article>
                ))
              )}

              {artifacts.length > 0 && (
                <section className="panel" aria-label="Published artifacts">
                  <div className="panel-header">
                    <h3 style={{ fontSize: "14px" }}>Published artifacts</h3>
                    <span className="muted num" style={{ fontSize: "12px" }}>
                      {artifacts.length}
                    </span>
                  </div>
                  <div style={{ display: "flex", flexDirection: "column", gap: "8px" }}>
                    {artifacts.map((art) => (
                      <div key={art.artifactId} className="artifact-row">
                        <div style={{ minWidth: 0 }}>
                          <div style={{ fontWeight: 500, fontSize: "13px" }}>{art.name}</div>
                          <div className="muted mono">
                            {art.sha256.slice(0, 12)}… · {art.sizeBytes.toLocaleString()} bytes
                          </div>
                        </div>
                        <button
                          type="button"
                          className="btn btn-sm"
                          onClick={() => onDownloadArtifact(art)}
                          disabled={downloadingArtifactId === art.artifactId}
                        >
                          {downloadingArtifactId === art.artifactId ? "Verifying…" : "Download"}
                        </button>
                      </div>
                    ))}
                  </div>
                </section>
              )}
            </>
          )}
        </div>
      </div>

      <div className="composer-wrap">
        <div className="composer-inner">
          <div className="composer-controls">
            <div className="composer-left-controls">
              <div className="segmented" role="group" aria-label="Execution permission">
                <button
                  type="button"
                  aria-pressed={permissionTier === "read_only"}
                  onClick={() => onChangePermissionTier("read_only")}
                >
                  Read-only
                </button>
                <button
                  type="button"
                  aria-pressed={permissionTier === "full_access"}
                  onClick={() => onChangePermissionTier("full_access")}
                >
                  Full access
                </button>
              </div>

              <label style={{ display: "inline-flex", alignItems: "center", gap: "6px", fontSize: "12px" }}>
                <span className="muted">Model</span>
                <select
                  className="select"
                  aria-label="Model"
                  value={selectedModel}
                  onChange={(e) => onChangeModel(e.target.value)}
                >
                  {models.length === 0 ? (
                    <option value="">Default model</option>
                  ) : (
                    models.map((m) => {
                      const key = `${m.provider}/${m.modelId}`;
                      return (
                        <option key={key} value={key}>
                          {m.name} ({Math.round(m.contextWindow / 1000)}k)
                        </option>
                      );
                    })
                  )}
                </select>
              </label>
            </div>

            {!connected && (
              <span className="muted" style={{ fontSize: "12px" }}>
                Connect to an agent gateway to send commands
              </span>
            )}
          </div>

          <form
            className="composer-box"
            onSubmit={(e) => {
              e.preventDefault();
              onSubmitDraft();
            }}
          >
            <textarea
              className="textarea"
              aria-label={selectedGoal ? "Reply to goal" : "New goal objective"}
              placeholder={
                selectedGoal
                  ? "Send input to this goal… (Cmd/Ctrl + Enter to send)"
                  : "Describe a new goal… (Cmd/Ctrl + Enter to send)"
              }
              value={draftText}
              onChange={(e) => onDraftChange(e.target.value)}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                  e.preventDefault();
                  onSubmitDraft();
                }
              }}
              rows={2}
            />
            <button
              type="submit"
              className="btn btn-primary"
              disabled={!connected || submitting || draftText.trim().length === 0}
            >
              {submitting ? "Sending…" : selectedGoal ? "Send input" : "Start goal"}
            </button>
          </form>
        </div>
      </div>
    </div>
  );
}
