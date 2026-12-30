import { useEffect, useMemo, useRef, useState } from "react";
import type { DecisionCardView, DecisionKind, GesangClient } from "@gesang/sdk";
import { formatRelativeTime } from "../state/storage.js";

interface InboxViewProps {
  client: GesangClient;
  decisions: DecisionCardView[];
  loading: boolean;
  onRefresh: () => Promise<void>;
  onAnnounce: (message: string) => void;
}

type InboxFilter = "pending" | "settled";

function decisionKindLabel(kind: DecisionKind): string {
  switch (kind) {
    case "tool_permission":
      return "Tool permission";
    case "choice":
      return "Choice";
    case "freeform":
      return "Question";
    case "approval_freeze":
      return "Approval freeze";
  }
}

function statusTagClass(status: DecisionCardView["status"]): string {
  switch (status) {
    case "resolved":
      return "tag tag-ok";
    case "pending":
      return "tag tag-warn";
    case "superseded":
    case "expired":
    case "canceled":
      return "tag";
  }
}

function extractCommandSnippet(detail: unknown): string | null {
  if (!detail || typeof detail !== "object") return null;
  const record = detail as Record<string, unknown>;
  if (typeof record.command === "string" && record.command.trim().length > 0) {
    return record.command;
  }
  if (typeof record.commandPreview === "string" && record.commandPreview.trim().length > 0) {
    return record.commandPreview;
  }
  return null;
}

function extractRawMetadata(detail: unknown): string | null {
  if (!detail || typeof detail !== "object") return null;
  const record = detail as Record<string, unknown>;
  if (Object.keys(record).length === 0) return null;
  if (extractCommandSnippet(detail) !== null) return null;
  return JSON.stringify(detail, null, 2);
}

export function InboxView({ client, decisions, loading, onRefresh, onAnnounce }: InboxViewProps) {
  const [filter, setFilter] = useState<InboxFilter>("pending");
  const [resolvingIds, setResolvingIds] = useState<Record<string, string>>({});
  const [timeoutWarnings, setTimeoutWarnings] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [replyDrafts, setReplyDrafts] = useState<Record<string, string>>({});
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});
  const dispatchTimers = useRef<Record<string, number>>({});

  useEffect(() => {
    return () => {
      for (const timerId of Object.values(dispatchTimers.current)) {
        window.clearTimeout(timerId);
      }
      dispatchTimers.current = {};
    };
  }, []);

  const pending = useMemo(
    () => decisions.filter((d) => d.status === "pending"),
    [decisions],
  );
  const settled = useMemo(
    () => decisions.filter((d) => d.status !== "pending"),
    [decisions],
  );
  const visible = filter === "pending" ? pending : settled;

  async function resolveCard(
    card: DecisionCardView,
    input: { optionId?: string | null; freeText?: string | null; approved?: boolean | null },
  ) {
    setErrors((prev) => {
      const next = { ...prev };
      delete next[card.decisionId];
      return next;
    });
    setTimeoutWarnings((prev) => {
      const next = { ...prev };
      delete next[card.decisionId];
      return next;
    });
    if (dispatchTimers.current[card.decisionId] !== undefined) {
      window.clearTimeout(dispatchTimers.current[card.decisionId]);
      delete dispatchTimers.current[card.decisionId];
    }
    setResolvingIds((prev) => ({ ...prev, [card.decisionId]: "Confirming..." }));
    try {
      const outcome = await client.resolveDecision(card.decisionId, input);
      if (outcome.kind === "dispatched") {
        setResolvingIds((prev) => ({
          ...prev,
          [card.decisionId]: "Sent to host — awaiting confirmation...",
        }));
        dispatchTimers.current[card.decisionId] = window.setTimeout(() => {
          delete dispatchTimers.current[card.decisionId];
          setResolvingIds((prev) => {
            const next = { ...prev };
            delete next[card.decisionId];
            return next;
          });
          setTimeoutWarnings((prev) => ({
            ...prev,
            [card.decisionId]:
              "Still awaiting host confirmation — you can refresh or retry.",
          }));
        }, 8000);
        onAnnounce(`Sent decision for ${card.title} to ${card.nodeName}.`);
      } else {
        setResolvingIds((prev) => {
          const next = { ...prev };
          delete next[card.decisionId];
          return next;
        });
        onAnnounce(`Settled ${card.title}.`);
      }
      setReplyDrafts((prev) => {
        const next = { ...prev };
        delete next[card.decisionId];
        return next;
      });
      await onRefresh();
    } catch (err) {
      setResolvingIds((prev) => {
        const next = { ...prev };
        delete next[card.decisionId];
        return next;
      });
      setErrors((prev) => ({
        ...prev,
        [card.decisionId]: err instanceof Error ? err.message : "Failed to submit decision.",
      }));
    }
  }

  return (
    <div className="view-container">
      <div className="page-header">
        <div>
          <h1>Inbox</h1>
        </div>
        <div className="header-actions">
          <div className="segmented" role="tablist" aria-label="Decision filter">
            <button
              type="button"
              role="tab"
              aria-selected={filter === "pending"}
              className={filter === "pending" ? "active" : ""}
              onClick={() => setFilter("pending")}
            >
              Pending (<span className="tabular">{pending.length}</span>)
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={filter === "settled"}
              className={filter === "settled" ? "active" : ""}
              onClick={() => setFilter("settled")}
            >
              Settled (<span className="tabular">{settled.length}</span>)
            </button>
          </div>
          <button type="button" className="btn" onClick={() => void onRefresh()} disabled={loading}>
            {loading ? "Refreshing..." : "Refresh"}
          </button>
        </div>
      </div>

      {visible.length === 0 ? (
        <div className="empty-state card">
          <h2>{filter === "pending" ? "All caught up" : "No settled decisions yet"}</h2>
          <p className="text-sm">
            {filter === "pending"
              ? "Pending tool permissions, questions, and approval freezes from connected hosts appear here."
              : "Resolved, superseded, expired, and canceled decisions are recorded here for audit."}
          </p>
        </div>
      ) : (
        <div className="card-stack">
          {visible.map((card) => {
            const snippet = extractCommandSnippet(card.detail);
            const rawMetadata = extractRawMetadata(card.detail);
            const isLong =
              snippet !== null && (snippet.length > 180 || snippet.split("\n").length > 6);
            const isExpanded = Boolean(expandedIds[card.decisionId]);
            const shownSnippet =
              snippet !== null && isLong && !isExpanded
                ? `${snippet.split("\n").slice(0, 6).join("\n").slice(0, 180)}...`
                : snippet;
            const statusText = resolvingIds[card.decisionId];
            const timeoutText = timeoutWarnings[card.decisionId];
            const errorText = errors[card.decisionId];
            const replyText = replyDrafts[card.decisionId] ?? "";

            return (
              <article key={card.decisionId} className="card">
                <div className="card-meta">
                  <span className="font-medium secondary">{card.nodeName}</span>
                  <span aria-hidden="true">·</span>
                  <span>{decisionKindLabel(card.kind)}</span>
                  <span aria-hidden="true">·</span>
                  <span className="tabular">{formatRelativeTime(card.createdAt)}</span>
                  <span className="tag mono">{card.sessionId}</span>
                  {card.status !== "pending" && (
                    <span className={statusTagClass(card.status)}>{card.status}</span>
                  )}
                </div>

                <h2 className="card-title">{card.title}</h2>
                <p className="secondary text-sm">{card.summary}</p>

                {shownSnippet !== null && (
                  <div>
                    <pre className="code-block">{shownSnippet}</pre>
                    {isLong && (
                      <button
                        type="button"
                        className="btn btn-ghost btn-sm mt-2"
                        onClick={() =>
                          setExpandedIds((prev) => ({
                            ...prev,
                            [card.decisionId]: !isExpanded,
                          }))
                        }
                      >
                        {isExpanded ? "Show less" : "Show more"}
                      </button>
                    )}
                  </div>
                )}

                {rawMetadata !== null && (
                  <details className="raw-detail">
                    <summary>Inspect details</summary>
                    <pre className="code-block">{rawMetadata}</pre>
                  </details>
                )}

                {timeoutText && (
                  <div className="callout callout-warn mt-3" role="status">
                    {timeoutText}
                  </div>
                )}

                {errorText && (
                  <div className="callout callout-err mt-3" role="alert">
                    {errorText}
                  </div>
                )}

                {statusText && (
                  <p className="muted text-xs mt-3" aria-live="polite">
                    {statusText}
                  </p>
                )}

                {card.status === "pending" && !statusText && (
                  <>
                    {card.options.length === 0 && card.kind === "approval_freeze" ? (
                      <div className="decision-actions">
                        <button
                          type="button"
                          className="btn btn-primary"
                          aria-label={`Approve: ${card.title}`}
                          onClick={() =>
                            void resolveCard(card, { optionId: "approve", approved: true })
                          }
                        >
                          Approve
                        </button>
                        <button
                          type="button"
                          className="btn btn-danger"
                          aria-label={`Deny: ${card.title}`}
                          onClick={() =>
                            void resolveCard(card, { optionId: "reject", approved: false })
                          }
                        >
                          Deny
                        </button>
                      </div>
                    ) : card.options.length > 0 ? (
                      <div className="decision-actions">
                        {card.options.map((opt) => {
                          const cls =
                            opt.style === "primary"
                              ? "btn btn-primary"
                              : opt.style === "destructive"
                                ? "btn btn-danger"
                                : "btn";
                          const isRecommended = card.recommendedOptionId === opt.id;
                          const approved =
                            opt.style === "destructive" ||
                            opt.id === "deny" ||
                            opt.id === "reject"
                              ? false
                              : card.kind === "approval_freeze" ||
                                  (card.kind === "tool_permission" &&
                                    (opt.id === "allow" || opt.id === "allow_session"))
                                ? true
                                : null;
                          return (
                            <button
                              key={opt.id}
                              type="button"
                              className={cls}
                              aria-label={`${opt.label}: ${card.title}`}
                              onClick={() =>
                                void resolveCard(card, { optionId: opt.id, approved })
                              }
                            >
                              {opt.label}
                              {isRecommended ? " (Recommended)" : ""}
                            </button>
                          );
                        })}
                      </div>
                    ) : null}

                    {card.allowFreeText && (
                      <form
                        className="inline-form"
                        onSubmit={(e) => {
                          e.preventDefault();
                          const trimmed = replyText.trim();
                          if (!trimmed) return;
                          void resolveCard(card, { freeText: trimmed });
                        }}
                      >
                        <label
                          htmlFor={`reply-${card.decisionId}`}
                          className="visually-hidden"
                        >
                          Reply to {card.title}
                        </label>
                        <input
                          id={`reply-${card.decisionId}`}
                          type="text"
                          className="input"
                          placeholder="Send a custom instruction or reply..."
                          value={replyText}
                          onChange={(e) =>
                            setReplyDrafts((prev) => ({
                              ...prev,
                              [card.decisionId]: e.target.value,
                            }))
                          }
                        />
                        <button
                          type="submit"
                          className="btn btn-primary"
                          disabled={!replyText.trim()}
                          aria-label={`Send reply: ${card.title}`}
                        >
                          Send
                        </button>
                      </form>
                    )}
                  </>
                )}

                {card.status !== "pending" && card.resolution && (
                  <div className="callout mt-3 text-xs">
                    Winner: <span className="font-medium">{card.resolution.winner}</span>
                    {card.resolution.optionId ? ` · Option: ${card.resolution.optionId}` : ""}
                    {card.resolution.freeText ? ` · Reply: ${card.resolution.freeText}` : ""}
                    {card.resolution.approved !== undefined && card.resolution.approved !== null
                      ? ` · ${card.resolution.approved ? "Approved" : "Rejected"}`
                      : ""}
                    {card.resolvedAt ? ` · ${formatRelativeTime(card.resolvedAt)}` : ""}
                  </div>
                )}
              </article>
            );
          })}
        </div>
      )}
    </div>
  );
}
