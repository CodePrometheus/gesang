import { useEffect, useMemo, useRef, useState } from "react";
import type {
  DistillMemoriesResponse,
  GesangClient,
  LineageDocKind,
  LineageDocRecord,
  LineageRevisionDiff,
  LineageTocResponse,
  MemoryCategory,
  MemoryRecord,
} from "@gesang/sdk";
import { formatRelativeTime } from "../state/storage.js";
import { ConfirmDialog } from "./ConfirmDialog.js";
import { MarkdownContent } from "./MarkdownContent.js";

interface MemoryViewProps {
  client: GesangClient;
  memories: MemoryRecord[];
  lineageDocs: LineageDocRecord[];
  loading: boolean;
  onRefresh: () => Promise<void>;
  onAnnounce: (message: string) => void;
}

type MemorySegment = "rules" | "lineage";

function lineageStageLabel(kind: LineageDocKind): string {
  switch (kind) {
    case "idea":
      return "Idea";
    case "spec":
      return "Spec";
    case "plan":
      return "Plan";
    case "pr":
      return "Release / PR";
  }
}

function memoryCategoryLabel(category: MemoryCategory): string {
  switch (category) {
    case "rule":
      return "Rule";
    case "decision":
      return "Decision";
    case "pitfall":
      return "Pitfall";
    case "preference":
      return "Preference";
  }
}

function memoryStatusLabel(status: MemoryRecord["status"]): string {
  switch (status) {
    case "approved":
      return "Approved";
    case "candidate":
      return "Pending review";
    case "superseded":
      return "Superseded";
    case "revoked":
      return "Revoked";
  }
}

function computeDepth(doc: LineageDocRecord, byId: Map<string, LineageDocRecord>): number {
  let depth = 0;
  let current = doc;
  const seen = new Set<string>([doc.docId]);
  while (current.parentDocId && depth < 3) {
    if (seen.has(current.parentDocId)) break;
    const parent = byId.get(current.parentDocId);
    if (!parent) break;
    seen.add(parent.docId);
    current = parent;
    depth++;
  }
  return depth;
}

export function MemoryView({
  client,
  memories,
  lineageDocs,
  loading,
  onRefresh,
  onAnnounce,
}: MemoryViewProps) {
  const [segment, setSegment] = useState<MemorySegment>("rules");
  const [categoryFilter, setCategoryFilter] = useState<"all" | MemoryCategory>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [searchHits, setSearchHits] = useState<MemoryRecord[] | null>(null);
  const [searching, setSearching] = useState(false);

  const [distilling, setDistilling] = useState(false);
  const [distillSummary, setDistillSummary] = useState<DistillMemoriesResponse | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [proposeOpen, setProposeOpen] = useState(false);
  const [revokeTarget, setRevokeTarget] = useState<MemoryRecord | null>(null);

  const [selectedDocId, setSelectedDocId] = useState<string | null>(null);
  const [toc, setToc] = useState<LineageTocResponse | null>(null);
  const [activeSectionSlug, setActiveSectionSlug] = useState<string | null>(null);
  const [activeSectionMarkdown, setActiveSectionMarkdown] = useState<string | null>(null);
  const [diffOpen, setDiffOpen] = useState(false);
  const [diffReport, setDiffReport] = useState<LineageRevisionDiff | null>(null);
  const [mobileDetailOpen, setMobileDetailOpen] = useState(false);
  const [docDialogMode, setDocDialogMode] = useState<"create" | "edit" | null>(null);

  const docsById = useMemo(
    () => new Map(lineageDocs.map((doc) => [doc.docId, doc])),
    [lineageDocs],
  );
  const selectedDoc = useMemo(() => {
    if (selectedDocId && docsById.has(selectedDocId)) {
      return docsById.get(selectedDocId) ?? null;
    }
    return lineageDocs[0] ?? null;
  }, [docsById, lineageDocs, selectedDocId]);

  useEffect(() => {
    if (!selectedDoc) {
      setToc(null);
      setActiveSectionSlug(null);
      setActiveSectionMarkdown(null);
      setDiffOpen(false);
      setDiffReport(null);
      return;
    }
    let cancelled = false;
    setActiveSectionSlug(null);
    setActiveSectionMarkdown(null);
    setDiffOpen(false);
    setDiffReport(null);
    void client
      .lineageToc(selectedDoc.docId)
      .then((res) => {
        if (!cancelled) setToc(res);
      })
      .catch(() => {
        if (!cancelled) setToc(null);
      });
    return () => {
      cancelled = true;
    };
  }, [client, selectedDoc?.docId, selectedDoc?.revision]);

  async function handleSelectSection(slug: string | null) {
    if (!selectedDoc || !slug) {
      setActiveSectionSlug(null);
      setActiveSectionMarkdown(null);
      return;
    }
    setActiveSectionSlug(slug);
    try {
      const read = await client.lineageReadSection(selectedDoc.docId, slug, {
        includeChildren: true,
      });
      setActiveSectionMarkdown(read.markdown);
    } catch {
      setActiveSectionMarkdown(null);
    }
  }

  async function handleToggleDiff() {
    if (!selectedDoc || selectedDoc.revision <= 1) return;
    if (diffOpen) {
      setDiffOpen(false);
      return;
    }
    setDiffOpen(true);
    try {
      const res = await client.lineageDiff(selectedDoc.docId, selectedDoc.revision - 1, {
        toRevision: selectedDoc.revision,
        acknowledge: false,
      });
      setDiffReport(res);
    } catch {
      setDiffReport(null);
    }
  }

  const visibleMemories = useMemo(() => {
    const base = searchHits ?? memories;
    if (categoryFilter === "all") return base;
    return base.filter((m) => m.category === categoryFilter);
  }, [memories, searchHits, categoryFilter]);

  async function handleSearch(e: React.FormEvent) {
    e.preventDefault();
    const trimmed = searchQuery.trim();
    if (!trimmed) {
      setSearchHits(null);
      return;
    }
    setSearching(true);
    setError(null);
    try {
      const hits = await client.searchMemories(trimmed, 30);
      setSearchHits(hits.map((h) => h.memory));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to search memories.");
    } finally {
      setSearching(false);
    }
  }

  async function handleDistill() {
    setDistilling(true);
    setError(null);
    try {
      const res = await client.distillMemories();
      setDistillSummary(res);
      onAnnounce(
        `Distillation scanned ${res.decisionsScanned} decisions and proposed ${res.candidatesProposed} candidates.`,
      );
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to trigger distillation.");
    } finally {
      setDistilling(false);
    }
  }

  async function handleRevokeMemory() {
    if (!revokeTarget) return;
    const target = revokeTarget;
    setRevokeTarget(null);
    setError(null);
    try {
      await client.revokeMemory(target.memoryId);
      onAnnounce(`Revoked memory ${target.title}.`);
      setSearchHits((prev) =>
        prev ? prev.filter((m) => m.memoryId !== target.memoryId) : null,
      );
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to revoke memory.");
    }
  }

  async function handleSyncParent(doc: LineageDocRecord) {
    setError(null);
    try {
      await client.syncLineageParent(doc.docId, doc.revision);
      onAnnounce(`Synced ${doc.slug} to parent revision.`);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to sync parent revision.");
    }
  }

  async function handleProposeFreeze(doc: LineageDocRecord) {
    setError(null);
    try {
      await client.proposeLineageFreeze(doc.docId);
      onAnnounce(`Freeze proposal created for ${doc.slug}. Check Inbox to approve.`);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to propose freeze.");
    }
  }

  const driftedCount = lineageDocs.filter((d) => d.drifted).length;

  return (
    <div className={segment === "lineage" ? "view-container flush" : "view-container"}>
      {segment === "rules" ? (
        <>
          <div className="page-header">
            <h1>Memory &amp; Lineage</h1>
            <div className="header-actions">
              <div className="segmented" role="tablist" aria-label="Memory section">
                <button
                  type="button"
                  role="tab"
                  aria-selected
                  className="active"
                  onClick={() => setSegment("rules")}
                >
                  Rules (<span className="tabular">{memories.length}</span>)
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={false}
                  onClick={() => setSegment("lineage")}
                >
                  Lineage (<span className="tabular">{lineageDocs.length}</span>)
                  {driftedCount > 0 && <span className="status-dot warn" aria-hidden="true" />}
                </button>
              </div>
              <button type="button" className="btn" onClick={() => setProposeOpen(true)}>
                Propose rule
              </button>
              <button
                type="button"
                className="btn"
                onClick={() => void handleDistill()}
                disabled={distilling}
              >
                {distilling ? "Distilling..." : "Distill now"}
              </button>
              <button
                type="button"
                className="btn"
                onClick={() => {
                  void client
                    .triggerTranscriptDistill()
                    .then(() =>
                      onAnnounce("Daytime transcript scan queued on online dev hosts."),
                    )
                    .catch((err) =>
                      setError(
                        err instanceof Error
                          ? err.message
                          : "Failed to queue transcript scan.",
                      ),
                    );
                }}
              >
                Scan daytime transcripts
              </button>
              <button
                type="button"
                className="btn"
                onClick={() => void onRefresh()}
                disabled={loading}
              >
                {loading ? "Refreshing..." : "Refresh"}
              </button>
            </div>
          </div>

          {error && (
            <div className="callout callout-err mb-3" role="alert">
              {error}
            </div>
          )}

          {distillSummary && (
            <div className="callout mb-3 text-sm" aria-live="polite">
              Scanned <span className="tabular font-medium">{distillSummary.decisionsScanned}</span>{" "}
              decisions · Proposed{" "}
              <span className="tabular font-medium">{distillSummary.candidatesProposed}</span>{" "}
              candidates · Skipped{" "}
              <span className="tabular font-medium">{distillSummary.skippedDuplicates}</span>{" "}
              duplicates · Weekly budget remaining:{" "}
              <span className="tabular font-medium">{distillSummary.weeklyRemaining}</span>.
            </div>
          )}

          <div className="row-between mb-3">
            <form className="search-form" onSubmit={(e) => void handleSearch(e)}>
              <label htmlFor="memory-search" className="visually-hidden">
                Search global memories
              </label>
              <input
                id="memory-search"
                type="search"
                className="input"
                placeholder="Search approved rules (FTS5)..."
                value={searchQuery}
                onChange={(e) => {
                  const val = e.target.value;
                  setSearchQuery(val);
                  if (!val.trim()) setSearchHits(null);
                }}
              />
              <button type="submit" className="btn" disabled={searching}>
                {searching ? "Searching..." : "Search"}
              </button>
              {searchHits !== null && (
                <button
                  type="button"
                  className="btn btn-ghost"
                  onClick={() => {
                    setSearchQuery("");
                    setSearchHits(null);
                  }}
                >
                  Clear
                </button>
              )}
            </form>

            <div className="chip-row" role="group" aria-label="Memory category">
              {(["all", "rule", "decision", "pitfall", "preference"] as const).map((cat) => (
                <button
                  key={cat}
                  type="button"
                  className={categoryFilter === cat ? "chip active" : "chip"}
                  onClick={() => setCategoryFilter(cat)}
                >
                  {cat === "all"
                    ? "All"
                    : cat.charAt(0).toUpperCase() + cat.slice(1)}
                </button>
              ))}
            </div>
          </div>

          {visibleMemories.length === 0 ? (
            <div className="empty-state card">
              <h2>No memories found</h2>
              <p className="text-sm">
                Propose a rule or run distillation to add candidate rules for owner approval.
              </p>
            </div>
          ) : (
            <div className="card-stack">
              {visibleMemories.map((mem) => (
                <article key={mem.memoryId} className="card">
                  <div className="card-meta">
                    <span className="tag">{memoryCategoryLabel(mem.category)}</span>
                    <span className="mono muted">{mem.scope}</span>
                    <span className="mono muted tabular">r{mem.revision}</span>
                    <span
                      className={
                        mem.status === "approved"
                          ? "tag tag-ok"
                          : mem.status === "candidate"
                            ? "tag tag-warn"
                            : "tag"
                      }
                    >
                      {memoryStatusLabel(mem.status)}
                    </span>
                    <span className="tabular">{formatRelativeTime(mem.validAt ?? mem.createdAt)}</span>
                  </div>
                  <div className="row-between">
                    <h2 className="card-title">{mem.title}</h2>
                    {mem.status === "approved" && (
                      <button
                        type="button"
                        className="btn btn-danger btn-sm"
                        aria-label={`Revoke memory: ${mem.title}`}
                        onClick={() => setRevokeTarget(mem)}
                      >
                        Revoke
                      </button>
                    )}
                  </div>
                  <MarkdownContent text={mem.body} className="secondary mt-2" />
                </article>
              ))}
            </div>
          )}
        </>
      ) : (
        <div className={mobileDetailOpen && selectedDoc ? "split-pane mobile-detail-open" : "split-pane"}>
          <aside className="split-list" aria-label="Lineage document tree">
            <div className="split-list-header">
              <div className="row-between">
                <h1 className="modal-title">Lineage</h1>
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  onClick={() => setDocDialogMode("create")}
                >
                  New document
                </button>
              </div>
              <div className="segmented" role="tablist" aria-label="Memory section">
                <button
                  type="button"
                  role="tab"
                  aria-selected={false}
                  onClick={() => setSegment("rules")}
                >
                  Rules (<span className="tabular">{memories.length}</span>)
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected
                  className="active"
                  onClick={() => setSegment("lineage")}
                >
                  Lineage (<span className="tabular">{lineageDocs.length}</span>)
                </button>
              </div>
            </div>

            <div className="split-list-scroll">
              {lineageDocs.length === 0 ? (
                <div className="empty-state">
                  <h3>No lineage documents yet</h3>
                  <p className="text-xs">
                    Start with an idea document, then attach spec, plan, and pr children.
                  </p>
                </div>
              ) : (
                lineageDocs.map((doc) => {
                  const depth = computeDepth(doc, docsById);
                  const indentCls = depth > 0 ? `lineage-indent-${Math.min(depth, 3)}` : "";
                  const isSelected = selectedDoc?.docId === doc.docId;
                  return (
                    <button
                      key={doc.docId}
                      type="button"
                      className={`lineage-node ${indentCls} ${isSelected ? "selected" : ""}`}
                      onClick={() => {
                        setSelectedDocId(doc.docId);
                        setMobileDetailOpen(true);
                      }}
                    >
                      <span className="row-between">
                        <span className="inline-title">
                          <span
                            className={
                              doc.status === "frozen" ? "status-dot ok" : "status-dot"
                            }
                          />
                          <span className="font-medium truncate">{doc.title}</span>
                        </span>
                        {doc.drifted && <span className="tag tag-warn">Drifted</span>}
                      </span>
                      <span className="muted text-xs">
                        {lineageStageLabel(doc.kind)} · Rev {doc.revision}
                        {doc.parentDocId
                          ? doc.drifted
                            ? " · Parent updated"
                            : " · Synced"
                          : ""}
                      </span>
                    </button>
                  );
                })
              )}
            </div>
          </aside>

          <section className="split-detail" aria-label="Lineage document detail">
            {!selectedDoc ? (
              <div className="empty-state">
                <h2>Select a document</h2>
                <p className="text-sm">Inspect revisions, drift reasons, and freeze status here.</p>
              </div>
            ) : (
              <>
                <header className="split-detail-header">
                  <div>
                    <button
                      type="button"
                      className="btn btn-ghost btn-sm mobile-only mb-2"
                      onClick={() => setMobileDetailOpen(false)}
                    >
                      Back to Lineage
                    </button>
                    <div className="card-meta">
                      <span className="tag">{lineageStageLabel(selectedDoc.kind)}</span>
                      <span
                        className={selectedDoc.status === "frozen" ? "tag tag-ok" : "tag"}
                      >
                        {selectedDoc.status === "frozen" ? "Frozen" : "Draft"}
                      </span>
                      <span className="muted text-xs tabular">
                        Revision {selectedDoc.revision}
                      </span>
                    </div>
                    <h2>{selectedDoc.title}</h2>
                  </div>
                  <div className="row-gap">
                    {selectedDoc.revision > 1 && (
                      <button
                        type="button"
                        className="btn"
                        onClick={() => void handleToggleDiff()}
                      >
                        {diffOpen
                          ? "Hide changes"
                          : `Compare changes (r${selectedDoc.revision - 1} -> r${selectedDoc.revision})`}
                      </button>
                    )}
                    {selectedDoc.drifted && selectedDoc.parentDocId && (
                      <button
                        type="button"
                        className="btn"
                        onClick={() => void handleSyncParent(selectedDoc)}
                      >
                        Sync parent
                      </button>
                    )}
                    {selectedDoc.status === "draft" && !selectedDoc.drifted && (
                      <button
                        type="button"
                        className="btn btn-primary"
                        onClick={() => void handleProposeFreeze(selectedDoc)}
                      >
                        Propose freeze
                      </button>
                    )}
                    <button
                      type="button"
                      className="btn"
                      onClick={() => {
                        void client
                          .triggerReviewCouncil(selectedDoc.docId)
                          .then(() => onAnnounce("Review council queued on online dev host."))
                          .catch((err) =>
                            setError(err instanceof Error ? err.message : "Failed to start review council."),
                          );
                      }}
                    >
                      Run Review Council
                    </button>
                    <button
                      type="button"
                      className="btn"
                      onClick={() => setDocDialogMode("edit")}
                    >
                      Edit revision
                    </button>
                  </div>
                </header>

                <div className="split-detail-scroll">
                  {error && (
                    <div className="callout callout-err" role="alert">
                      {error}
                    </div>
                  )}
                  {selectedDoc.drifted && (
                    <div className="callout callout-warn">
                      <div className="font-semibold mb-2">Upstream drift detected</div>
                      {selectedDoc.driftReasons.map((reason, idx) => (
                        <div key={idx} className="text-xs">
                          {reason}
                        </div>
                      ))}
                    </div>
                  )}
                  {diffOpen && diffReport && (
                    <section className="card mb-3" aria-label="Revision changes">
                      <div className="row-between mb-2">
                        <h3 className="card-title text-sm">
                          Changes from r{diffReport.fromRevision} to r{diffReport.toRevision}
                        </h3>
                        <span className="muted text-xs">
                          {diffReport.addedSections.length} added ·{" "}
                          {diffReport.removedSections.length} removed ·{" "}
                          {diffReport.modifiedSections.length} modified
                        </span>
                      </div>
                      {!diffReport.hasChanges ? (
                        <p className="muted text-xs">No section differences recorded.</p>
                      ) : (
                        <div className="col-stack-sm">
                          {diffReport.addedSections.map((s) => (
                            <div key={`add-${s.sectionSlug}`} className="callout callout-ok text-xs">
                              Added section: {s.title}
                            </div>
                          ))}
                          {diffReport.removedSections.map((s) => (
                            <div key={`rem-${s.sectionSlug}`} className="callout callout-err text-xs">
                              Removed section: {s.title}
                            </div>
                          ))}
                          {diffReport.modifiedSections.map((m) => (
                            <div key={`mod-${m.sectionSlug}`} className="card">
                              <div className="font-medium text-xs mb-1">{m.title}</div>
                              <pre className="mono text-xs overflow-auto">
                                {m.unifiedDiff}
                              </pre>
                            </div>
                          ))}
                        </div>
                      )}
                    </section>
                  )}
                  {toc && toc.sections.length > 0 && (
                    <nav className="card mb-3" aria-label="Section outline">
                      <div className="row-between mb-2">
                        <span className="text-xs font-semibold">
                          Section outline ({toc.sections.length})
                        </span>
                        <span className="muted text-xs tabular">
                          ~{toc.totalEstimatedTokens} tok total
                        </span>
                      </div>
                      <div className="row-gap flex-wrap">
                        <button
                          type="button"
                          className={activeSectionSlug === null ? "btn btn-sm btn-primary" : "btn btn-sm"}
                          onClick={() => void handleSelectSection(null)}
                        >
                          Full document
                        </button>
                        {toc.sections.map((sec) => (
                          <button
                            key={sec.sectionSlug}
                            type="button"
                            className={
                              activeSectionSlug === sec.sectionSlug
                                ? "btn btn-sm btn-primary"
                                : "btn btn-sm"
                            }
                            onClick={() => void handleSelectSection(sec.sectionSlug)}
                          >
                            {sec.title} · ~{sec.estimatedTokens} tok
                          </button>
                        ))}
                      </div>
                    </nav>
                  )}
                  <div className="doc-reader">
                    <MarkdownContent
                      text={
                        activeSectionSlug !== null && activeSectionMarkdown !== null
                          ? activeSectionMarkdown
                          : selectedDoc.bodyMarkdown
                      }
                    />
                  </div>
                </div>
              </>
            )}
          </section>
        </div>
      )}

      <ProposeMemoryDialog
        open={proposeOpen}
        client={client}
        onClose={() => setProposeOpen(false)}
        onProposed={async () => {
          setProposeOpen(false);
          onAnnounce("Rule proposed. Open Inbox to approve and freeze.");
          await onRefresh();
        }}
      />

      <LineageDocDialog
        mode={docDialogMode}
        client={client}
        allDocs={lineageDocs}
        existing={docDialogMode === "edit" ? selectedDoc : null}
        onClose={() => setDocDialogMode(null)}
        onSaved={async (saved) => {
          setDocDialogMode(null);
          setSelectedDocId(saved.docId);
          onAnnounce(`Saved ${saved.slug} (r${saved.revision}).`);
          await onRefresh();
        }}
      />

      <ConfirmDialog
        open={revokeTarget !== null}
        title="Revoke approved memory"
        description={
          revokeTarget
            ? `Revoke "${revokeTarget.title}"? Connected hosts will drop it from SessionStart context on the next sync.`
            : ""
        }
        confirmLabel="Revoke"
        destructive
        onConfirm={() => void handleRevokeMemory()}
        onCancel={() => setRevokeTarget(null)}
      />
    </div>
  );
}

function ProposeMemoryDialog({
  open,
  client,
  onClose,
  onProposed,
}: {
  open: boolean;
  client: GesangClient;
  onClose: () => void;
  onProposed: () => Promise<void>;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [category, setCategory] = useState<MemoryCategory>("rule");
  const [scope, setScope] = useState("global");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (open && !dialog.open) {
      setError(null);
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
    if (!title.trim() || !body.trim()) return;
    setSubmitting(true);
    setError(null);
    try {
      await client.proposeMemory({
        category,
        scope: scope.trim() || "global",
        title: title.trim(),
        body: body.trim(),
      });
      setTitle("");
      setBody("");
      await onProposed();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to propose memory.");
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <dialog ref={ref} className="modal-dialog" aria-labelledby="propose-memory-title">
      <h2 id="propose-memory-title" className="modal-title">
        Propose global rule
      </h2>
      <p className="muted text-xs mb-2">
        Proposals stay as candidates until approved from the Inbox.
      </p>
      {error && (
        <div className="callout callout-err mb-2" role="alert">
          {error}
        </div>
      )}
      <form className="dialog-form" onSubmit={(e) => void handleSubmit(e)}>
        <div className="field">
          <label htmlFor="mem-cat">Category</label>
          <select
            id="mem-cat"
            className="select"
            value={category}
            onChange={(e) => setCategory(e.target.value as MemoryCategory)}
            autoFocus
          >
            <option value="rule">Rule</option>
            <option value="decision">Decision</option>
            <option value="pitfall">Pitfall</option>
            <option value="preference">Preference</option>
          </select>
        </div>
        <div className="field">
          <label htmlFor="mem-scope">Scope</label>
          <input
            id="mem-scope"
            type="text"
            className="input mono"
            value={scope}
            onChange={(e) => setScope(e.target.value)}
          />
        </div>
        <div className="field">
          <label htmlFor="mem-title">Title</label>
          <input
            id="mem-title"
            type="text"
            className="input"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            required
          />
        </div>
        <div className="field">
          <label htmlFor="mem-body">Rule text</label>
          <textarea
            id="mem-body"
            className="textarea"
            value={body}
            onChange={(e) => setBody(e.target.value)}
            required
          />
        </div>
        <div className="dialog-actions">
          <button type="button" className="btn" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="btn btn-primary" disabled={submitting}>
            {submitting ? "Submitting..." : "Propose"}
          </button>
        </div>
      </form>
    </dialog>
  );
}

function LineageDocDialog({
  mode,
  client,
  allDocs,
  existing,
  onClose,
  onSaved,
}: {
  mode: "create" | "edit" | null;
  client: GesangClient;
  allDocs: LineageDocRecord[];
  existing: LineageDocRecord | null;
  onClose: () => void;
  onSaved: (doc: LineageDocRecord) => Promise<void>;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [slug, setSlug] = useState("");
  const [kind, setKind] = useState<LineageDocKind>("idea");
  const [parentDocId, setParentDocId] = useState("");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (mode !== null && !dialog.open) {
      setError(null);
      if (mode === "edit" && existing) {
        setSlug(existing.slug);
        setKind(existing.kind);
        setParentDocId(existing.parentDocId ?? "");
        setTitle(existing.title);
        setBody(existing.bodyMarkdown);
      } else {
        setSlug("");
        setKind("idea");
        setParentDocId("");
        setTitle("");
        setBody("");
      }
      dialog.showModal();
    } else if (mode === null && dialog.open) {
      dialog.close();
    }
  }, [mode, existing]);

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
    if (!slug.trim() || !title.trim() || !body.trim()) return;
    setSubmitting(true);
    setError(null);
    try {
      const saved = await client.upsertLineageDoc({
        slug: slug.trim(),
        kind,
        title: title.trim(),
        bodyMarkdown: body.trim(),
        parentDocId: parentDocId || null,
        ...(mode === "edit" && existing ? { expectedRevision: existing.revision } : {}),
      });
      await onSaved(saved);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save lineage document.");
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <dialog ref={ref} className="modal-dialog" aria-labelledby="lineage-dialog-title">
      <h2 id="lineage-dialog-title" className="modal-title">
        {mode === "edit" ? "Edit lineage revision" : "New lineage document"}
      </h2>
      {error && (
        <div className="callout callout-err mb-2" role="alert">
          {error}
        </div>
      )}
      <form className="dialog-form" onSubmit={(e) => void handleSubmit(e)}>
        <div className="field">
          <label htmlFor="doc-slug">Slug</label>
          <input
            id="doc-slug"
            type="text"
            className="input mono"
            placeholder="multi-host-spec"
            value={slug}
            disabled={mode === "edit"}
            onChange={(e) => setSlug(e.target.value)}
            required
            autoFocus={mode === "create"}
          />
        </div>
        <div className="field">
          <label htmlFor="doc-kind">Kind</label>
          <select
            id="doc-kind"
            className="select"
            value={kind}
            disabled={mode === "edit"}
            onChange={(e) => setKind(e.target.value as LineageDocKind)}
          >
            <option value="idea">Idea</option>
            <option value="spec">Spec</option>
            <option value="plan">Plan</option>
            <option value="pr">PR</option>
          </select>
        </div>
        <div className="field">
          <label htmlFor="doc-parent">Parent document (optional)</label>
          <select
            id="doc-parent"
            className="select"
            value={parentDocId}
            onChange={(e) => setParentDocId(e.target.value)}
          >
            <option value="">None (root)</option>
            {allDocs
              .filter((d) => !existing || d.docId !== existing.docId)
              .map((d) => (
                <option key={d.docId} value={d.docId}>
                  {d.kind}: {d.slug} (r{d.revision})
                </option>
              ))}
          </select>
        </div>
        <div className="field">
          <label htmlFor="doc-title">Title</label>
          <input
            id="doc-title"
            type="text"
            className="input"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            required
            autoFocus={mode === "edit"}
          />
        </div>
        <div className="field">
          <label htmlFor="doc-body">Markdown body</label>
          <textarea
            id="doc-body"
            className="textarea textarea-mono"
            value={body}
            onChange={(e) => setBody(e.target.value)}
            required
          />
        </div>
        <div className="dialog-actions">
          <button type="button" className="btn" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="btn btn-primary" disabled={submitting}>
            {submitting ? "Saving..." : "Save"}
          </button>
        </div>
      </form>
    </dialog>
  );
}
