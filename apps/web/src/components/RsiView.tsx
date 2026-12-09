import { useEffect, useState } from "react";
import type {
  CorrectionKind,
  HeldChange,
  LoopChange,
  LoopSettings,
  LoopSettingsPatch,
  LoopStanding,
} from "@gesang/sdk";

interface RsiViewProps {
  standing: LoopStanding | null;
  changes: LoopChange[];
  held: HeldChange[];
  corrections: CorrectionKind[];
  settings: LoopSettings | null;
  loading: boolean;
  error: string | null;
  onRefresh: () => void;
  onUndoChange: (id: string) => Promise<void>;
  onDecideHeld: (id: string, approve: boolean) => Promise<void>;
  onAnswerCorrection: (key: string, learn: boolean) => Promise<void>;
  onUpdateSettings: (patch: LoopSettingsPatch) => Promise<void>;
}

export function RsiView({
  standing,
  changes,
  held,
  corrections,
  settings,
  loading,
  error,
  onRefresh,
  onUndoChange,
  onDecideHeld,
  onAnswerCorrection,
  onUpdateSettings,
}: RsiViewProps) {
  const [budgetInput, setBudgetInput] = useState("");
  const [holdForReview, setHoldForReview] = useState(false);
  const [savingSettings, setSavingSettings] = useState(false);

  useEffect(() => {
    if (settings) {
      setBudgetInput(settings.weeklyBudgetUsd !== null ? String(settings.weeklyBudgetUsd) : "");
      setHoldForReview(settings.holdForReview);
    }
  }, [settings]);

  const saveSettings = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingSettings(true);
    try {
      const trimmed = budgetInput.trim();
      const weeklyBudgetUsd = trimmed === "" ? null : Number(trimmed);
      await onUpdateSettings({
        weeklyBudgetUsd: weeklyBudgetUsd !== null && Number.isFinite(weeklyBudgetUsd) ? weeklyBudgetUsd : null,
        holdForReview,
      });
    } finally {
      setSavingSettings(false);
    }
  };

  return (
    <div className="main-scroll">
      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "12px" }}>
        <div>
          <h2 style={{ fontSize: "18px" }}>Recursive self-improvement</h2>
          <p className="muted" style={{ fontSize: "13px" }}>
            Inspect adopted layer changes, approve held proposals, and manage weekly budget policy.
          </p>
        </div>
        <button type="button" className="btn btn-sm" onClick={onRefresh} disabled={loading}>
          {loading ? "Refreshing…" : "Refresh"}
        </button>
      </div>

      {error && (
        <div className="inline-error" role="alert">
          <span>{error}</span>
          <button type="button" className="btn btn-sm" onClick={onRefresh}>
            Retry
          </button>
        </div>
      )}

      <div className="kpi-strip">
        <div className="kpi-cell">
          <span className="kpi-label">Layer version</span>
          <span className="kpi-value">{standing ? `v${standing.version}` : "—"}</span>
        </div>
        <div className="kpi-cell">
          <span className="kpi-label">In use</span>
          <span className="kpi-value">{standing ? standing.inUse : "—"}</span>
        </div>
        <div className="kpi-cell">
          <span className="kpi-label">Held proposals</span>
          <span className="kpi-value">{standing ? standing.held : "—"}</span>
        </div>
        <div className="kpi-cell">
          <span className="kpi-label">Corrections</span>
          <span className="kpi-value">{standing ? standing.corrections : "—"}</span>
        </div>
        <div className="kpi-cell">
          <span className="kpi-label">Weekly spend</span>
          <span className="kpi-value">
            {standing
              ? `$${standing.spentUsd.toFixed(2)}${
                  standing.weeklyBudgetUsd !== null ? ` / $${standing.weeklyBudgetUsd.toFixed(2)}` : ""
                }`
              : "—"}
          </span>
        </div>
      </div>

      <section className="panel" aria-labelledby="rsi-settings-heading">
        <div className="panel-header">
          <h3 id="rsi-settings-heading" style={{ fontSize: "15px" }}>
            Budget &amp; review policy
          </h3>
        </div>
        <form onSubmit={saveSettings} className="form-grid">
          <div className="field">
            <label htmlFor="rsi-budget">Weekly budget (USD, blank for unlimited)</label>
            <input
              id="rsi-budget"
              type="number"
              min={0}
              step="0.5"
              className="input num"
              style={{ textAlign: "left" }}
              value={budgetInput}
              onChange={(e) => setBudgetInput(e.target.value)}
            />
          </div>
          <div className="field">
            <label style={{ display: "inline-flex", alignItems: "center", gap: "8px", cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={holdForReview}
                onChange={(e) => setHoldForReview(e.target.checked)}
              />
              <span>Hold proposals for explicit approval</span>
            </label>
          </div>
          <div>
            <button type="submit" className="btn btn-primary" disabled={savingSettings}>
              {savingSettings ? "Saving…" : "Save policy"}
            </button>
          </div>
        </form>
      </section>

      {held.length > 0 && (
        <section className="panel" aria-labelledby="rsi-held-heading">
          <div className="panel-header">
            <h3 id="rsi-held-heading" style={{ fontSize: "15px" }}>
              Held proposals awaiting approval
            </h3>
            <span className="muted num" style={{ fontSize: "12px" }}>
              {held.length}
            </span>
          </div>
          <div style={{ display: "flex", flexDirection: "column", gap: "10px" }}>
            {held.map((h) => (
              <div key={h.id} className="entry-card">
                <div className="entry-header">
                  <span>
                    {h.kind}
                    {h.skill ? ` · ${h.skill}` : ""}
                  </span>
                  <span className="mono">{h.id}</span>
                </div>
                <div style={{ fontWeight: 500, fontSize: "13px" }}>{h.text}</div>
                <div className="muted" style={{ fontSize: "12px" }}>
                  Failure: {h.failure} · Prediction: {h.prediction}
                </div>
                <div style={{ display: "flex", gap: "8px", marginTop: "4px" }}>
                  <button
                    type="button"
                    className="btn btn-sm btn-primary"
                    onClick={() => void onDecideHeld(h.id, true)}
                  >
                    Approve
                  </button>
                  <button
                    type="button"
                    className="btn btn-sm btn-danger"
                    onClick={() => void onDecideHeld(h.id, false)}
                  >
                    Reject
                  </button>
                </div>
              </div>
            ))}
          </div>
        </section>
      )}

      {corrections.length > 0 && (
        <section className="panel" aria-labelledby="rsi-corr-heading">
          <div className="panel-header">
            <h3 id="rsi-corr-heading" style={{ fontSize: "15px" }}>
              Recurring corrections
            </h3>
            <span className="muted num" style={{ fontSize: "12px" }}>
              {corrections.length}
            </span>
          </div>
          <div style={{ display: "flex", flexDirection: "column", gap: "10px" }}>
            {corrections.map((c) => (
              <div key={c.key} className="entry-card">
                <div className="entry-header">
                  <span className="mono">{c.key}</span>
                  <span className="num">{c.sessions} sessions</span>
                </div>
                <div className="muted" style={{ fontSize: "12px" }}>
                  {c.examples.join(" · ")}
                </div>
                <div style={{ display: "flex", gap: "8px", marginTop: "4px" }}>
                  <button
                    type="button"
                    className="btn btn-sm btn-primary"
                    onClick={() => void onAnswerCorrection(c.key, true)}
                  >
                    Learn
                  </button>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void onAnswerCorrection(c.key, false)}
                  >
                    Ignore
                  </button>
                </div>
              </div>
            ))}
          </div>
        </section>
      )}

      <section className="panel" aria-labelledby="rsi-changes-heading">
        <div className="panel-header">
          <h3 id="rsi-changes-heading" style={{ fontSize: "15px" }}>
            Evaluated changes
          </h3>
          <span className="muted num" style={{ fontSize: "12px" }}>
            {changes.length}
          </span>
        </div>
        <div className="table-wrapper" tabIndex={0} role="region" aria-label="Evaluated changes table">
          <table className="data-table">
            <thead>
              <tr>
                <th>Change</th>
                <th>Kind</th>
                <th>Status</th>
                <th>Added</th>
                <th className="num">Action</th>
              </tr>
            </thead>
            <tbody>
              {changes.length === 0 ? (
                <tr>
                  <td colSpan={5} className="muted" style={{ textAlign: "center", padding: "20px" }}>
                    No evaluated improvement changes recorded yet.
                  </td>
                </tr>
              ) : (
                changes.map((c) => (
                  <tr key={c.id}>
                    <th scope="row" style={{ fontWeight: 400 }}>
                      <div>{c.text}</div>
                      <div className="muted mono">{c.id}</div>
                    </th>
                    <td data-label="Kind">{c.kind}</td>
                    <td data-label="Status">
                      <span className="status-dot-wrap">
                        <span className="status-dot" data-tone={c.archived ? "warn" : "ok"} />
                        {c.archived ? "Archived" : "Active"}
                      </span>
                    </td>
                    <td data-label="Added" className="mono">
                      {c.added}
                    </td>
                    <td data-label="Action" className="num">
                      {!c.archived ? (
                        <button
                          type="button"
                          className="btn btn-sm"
                          onClick={() => void onUndoChange(c.id)}
                        >
                          Undo
                        </button>
                      ) : (
                        <span className="muted">—</span>
                      )}
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </section>
    </div>
  );
}
