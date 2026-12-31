import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { DecisionCardView, DecisionKind, GesangClient, QuickIdeaRecord } from "@gesang/sdk";
import { formatRelativeTime } from "../state/storage.js";
import { MarkdownContent } from "./MarkdownContent.js";

interface InboxViewProps {
  client: GesangClient;
  decisions: DecisionCardView[];
  loading: boolean;
  onRefresh: () => Promise<void>;
  onAnnounce: (message: string) => void;
  sduiSlot?: ReactNode;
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

function decisionStatusLabel(status: DecisionCardView["status"]): string {
  switch (status) {
    case "resolved":
      return "Resolved";
    case "pending":
      return "Pending";
    case "superseded":
      return "Superseded";
    case "expired":
      return "Expired";
    case "canceled":
      return "Canceled";
  }
}

function winnerLabel(winner: string): string {
  switch (winner) {
    case "owner":
      return "You";
    case "mobile":
      return "Mobile";
    case "terminal":
      return "Terminal";
    case "timeout":
      return "Timed out";
    default:
      return winner;
  }
}

const RAW_UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function formatSessionLabel(sessionId: string): string | null {
  if (!sessionId) return null;
  if (sessionId === "memory-hub") return null;
  if (sessionId.startsWith("orca-item:") || sessionId.startsWith("orca:item:")) return null;
  if (sessionId.startsWith("council-")) return "Spec review";
  if (sessionId === "transcript-distill") return "Session review";
  if (RAW_UUID_RE.test(sessionId)) return null;
  if (sessionId.includes("-") && sessionId.length >= 24 && /[0-9a-f]{8}/i.test(sessionId)) {
    return null;
  }
  return sessionId;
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

interface StructuredDetail {
  command: string | null;
  context: string | null;
  proseBody: string | null;
  doneMeans: string | null;
  cwd: string | null;
  toolName: string | null;
  pills: string[];
}

function asNonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function extractStructuredDetail(
  detail: unknown,
  summary: string,
  title: string,
): StructuredDetail {
  const empty: StructuredDetail = {
    command: null,
    context: null,
    proseBody: null,
    doneMeans: null,
    cwd: null,
    toolName: null,
    pills: [],
  };
  if (!detail || typeof detail !== "object") return empty;
  const record = detail as Record<string, unknown>;
  const summaryTrimmed = summary.trim();
  const titleTrimmed = title.trim();

  const command = asNonEmptyString(record.command) ?? asNonEmptyString(record.commandPreview);
  const rawContext =
    asNonEmptyString(record.context) ?? asNonEmptyString(record.questionText);
  const summaryLower = summaryTrimmed.toLowerCase();
  const titleLower = titleTrimmed.toLowerCase();
  const context =
    rawContext &&
    rawContext !== summaryTrimmed &&
    rawContext !== titleTrimmed &&
    !titleLower.includes(rawContext.toLowerCase()) &&
    !summaryLower.includes(rawContext.toLowerCase())
      ? rawContext
      : null;

  const rawBody = asNonEmptyString(record.body);
  const proseBody =
    rawBody &&
    rawBody !== summaryTrimmed &&
    rawBody !== rawContext &&
    !titleLower.includes(rawBody.toLowerCase())
      ? rawBody
      : null;

  const doneMeans = asNonEmptyString(record.doneMeans);
  const cwd = asNonEmptyString(record.cwd);
  const toolName = asNonEmptyString(record.toolName);

  const pills: string[] = [];
  if (toolName) pills.push(`Tool: ${toolName}`);
  if (cwd) pills.push(`CWD: ${cwd}`);

  const botName = asNonEmptyString(record.botName);
  const itemNumber = typeof record.itemNumber === "number" ? record.itemNumber : null;
  if (botName && itemNumber !== null) {
    pills.push(`Bot: ${botName} #${itemNumber}`);
  } else if (itemNumber !== null) {
    pills.push(`Item #${itemNumber}`);
  }

  const category = asNonEmptyString(record.category);
  const scope = asNonEmptyString(record.scope);
  if (category) pills.push(`Category: ${category}`);
  if (scope) pills.push(`Scope: ${scope}`);

  const lineageKind = asNonEmptyString(record.kind);
  const slug = asNonEmptyString(record.slug);
  const revision = typeof record.revision === "number" ? record.revision : null;
  const contentSha = asNonEmptyString(record.contentSha256);
  if (lineageKind) pills.push(`Stage: ${lineageKind}`);
  if (slug) pills.push(`Slug: ${slug}`);
  if (revision !== null) pills.push(`Revision: r${revision}`);
  if (contentSha) pills.push(`SHA-256: ${contentSha.slice(0, 10)}`);

  return { command, context, proseBody, doneMeans, cwd, toolName, pills };
}

export function InboxView({
  client,
  decisions,
  loading,
  onRefresh,
  onAnnounce,
  sduiSlot,
}: InboxViewProps) {
  const [filter, setFilter] = useState<InboxFilter>("pending");
  const [quickIdea, setQuickIdea] = useState("");
  const [savingIdea, setSavingIdea] = useState(false);
  const [ideas, setIdeas] = useState<QuickIdeaRecord[]>([]);
  const [dispatchingBatch, setDispatchingBatch] = useState(false);

  const loadIdeas = async () => {
    try {
      const list = await client.listQuickIdeas();
      setIdeas(list.filter((i) => i.status !== "archived"));
    } catch {
      // Older hub without /v1/ideas
    }
  };

  useEffect(() => {
    void loadIdeas();
  }, [client, decisions.length]);

  async function handleQuickIdeaSubmit(e: React.FormEvent) {
    e.preventDefault();
    const cleaned = quickIdea.trim();
    if (!cleaned) return;
    setSavingIdea(true);
    try {
      await client.createQuickIdea(cleaned);
      setQuickIdea("");
      onAnnounce("Idea captured for automatic triage.");
      await loadIdeas();
    } catch (err) {
      onAnnounce(err instanceof Error ? err.message : "Failed to save idea.");
    } finally {
      setSavingIdea(false);
    }
  }

  async function handleDispatchSmallBatch() {
    setDispatchingBatch(true);
    try {
      const res = await client.dispatchIdeaBatch({ maxBatchSize: 5 });
      onAnnounce(`Dispatched ${res.dispatchedIdeas.length} small idea(s) to dev host.`);
      await loadIdeas();
    } catch (err) {
      onAnnounce(err instanceof Error ? err.message : "Failed to dispatch small batch.");
    } finally {
      setDispatchingBatch(false);
    }
  }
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
    <div className="view-container view-narrow">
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
              Pending <span className="seg-count tabular">{pending.length}</span>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={filter === "settled"}
              className={filter === "settled" ? "active" : ""}
              onClick={() => setFilter("settled")}
            >
              Settled <span className="seg-count tabular">{settled.length}</span>
            </button>
          </div>
          <button type="button" className="btn" onClick={() => void onRefresh()} disabled={loading}>
            {loading ? "Refreshing..." : "Refresh"}
          </button>
        </div>
      </div>

      {sduiSlot}

      <form className="command-bar mb-3" onSubmit={(e) => void handleQuickIdeaSubmit(e)}>
        <svg className="command-bar-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <line x1="12" y1="5" x2="12" y2="19" />
          <line x1="5" y1="12" x2="19" y2="12" />
        </svg>
        <input
          type="text"
          className="command-bar-input"
          aria-label="Quick idea"
          placeholder="Capture an idea, bug, or follow-up…"
          value={quickIdea}
          onChange={(e) => setQuickIdea(e.target.value)}
        />
        <button type="submit" className="btn btn-sm" disabled={savingIdea || !quickIdea.trim()}>
          {savingIdea ? "Adding..." : "Add"}
        </button>
      </form>

      {ideas.length > 0 && (
        <section className="list-frame mb-3" aria-label="Quick ideas queue">
          <div className="list-frame-header">
            <h2 className="list-frame-title">
              Quick ideas <span className="seg-count tabular">{ideas.length}</span>
            </h2>
            {ideas.some((i) => i.status === "queued_small" || i.status === "inbox") && (
              <button
                type="button"
                className="btn btn-sm"
                disabled={dispatchingBatch}
                onClick={() => void handleDispatchSmallBatch()}
              >
                {dispatchingBatch ? "Dispatching..." : "Dispatch batch"}
              </button>
            )}
          </div>
          <div className="list-frame-rows">
            {ideas.slice(0, 6).map((idea) => {
              const sizeLabel = idea.sizeBucket === "large" ? "Large" : idea.sizeBucket === "small" ? "Small" : "Inbox";
              const catLabel = idea.category
                ? idea.category.charAt(0).toUpperCase() + idea.category.slice(1)
                : null;
              const badge = catLabel ? `${sizeLabel} · ${catLabel}` : sizeLabel;
              return (
                <div key={idea.ideaId} className="list-frame-row">
                  <div className="list-frame-row-main">
                    <div className="text-sm font-medium">{idea.rawText}</div>
                    <div className="text-xs muted">
                      {badge}
                      {idea.repoHint ? ` · ${idea.repoHint}` : ""}
                      {idea.status === "done" && idea.proofSummary
                        ? ` · Done: ${idea.proofSummary}`
                        : ""}
                    </div>
                  </div>
                  <span className={idea.status === "done" ? "tag tag-ok" : "tag"}>
                    {idea.status === "queued_small"
                      ? "Queued"
                      : idea.status === "dispatched"
                        ? "Dispatched"
                        : idea.status === "done"
                          ? "Done"
                          : "Triaging"}
                  </span>
                </div>
              );
            })}
          </div>
        </section>
      )}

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
            const detail = extractStructuredDetail(card.detail, card.summary, card.title);
            const sessionLabel = formatSessionLabel(card.sessionId);
            const snippet = detail.command;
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
                  {sessionLabel && <span className="tag">{sessionLabel}</span>}
                  {card.status !== "pending" && (
                    <span className={statusTagClass(card.status)}>
                      {decisionStatusLabel(card.status)}
                    </span>
                  )}
                </div>

                <h2 className="card-title">{card.title}</h2>
                {detail.context && (
                  <MarkdownContent text={detail.context} className="detail-context" />
                )}
                <MarkdownContent text={card.summary} className="secondary" />
                {detail.proseBody && (
                  <MarkdownContent text={detail.proseBody} className="detail-prose" />
                )}
                {detail.doneMeans && (
                  <div className="muted text-xs mt-2">
                    <span className="font-medium">Done when:</span>
                    <MarkdownContent text={detail.doneMeans} className="muted" />
                  </div>
                )}

                {detail.pills.length > 0 && (
                  <div className="detail-pills">
                    {detail.pills.map((pill) => (
                      <span key={pill} className="tag mono">
                        {pill}
                      </span>
                    ))}
                  </div>
                )}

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
                    Resolved by:{" "}
                    <span className="font-medium">{winnerLabel(card.resolution.winner)}</span>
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
