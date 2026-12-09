import { useState } from "react";
import type {
  Schedule,
  ScheduleDefinition,
  WebhookTrigger,
  WebhookTriggerDefinition,
} from "@gesang/sdk";
import { ConfirmDialog } from "./ConfirmDialog";

interface SchedulesWebhooksViewProps {
  schedules: Schedule[];
  webhooks: WebhookTrigger[];
  loading: boolean;
  error: string | null;
  onRefresh: () => void;
  onCreateSchedule: (def: Omit<ScheduleDefinition, "authorization">) => Promise<void>;
  onDeleteSchedule: (id: string) => Promise<void>;
  onCreateWebhook: (def: Omit<WebhookTriggerDefinition, "authorization">) => Promise<void>;
  onDeleteWebhook: (id: string) => Promise<void>;
}

export function SchedulesWebhooksView({
  schedules,
  webhooks,
  loading,
  error,
  onRefresh,
  onCreateSchedule,
  onDeleteSchedule,
  onCreateWebhook,
  onDeleteWebhook,
}: SchedulesWebhooksViewProps) {
  const [schedName, setSchedName] = useState("");
  const [schedMode, setSchedMode] = useState<"cron" | "everyMs">("cron");
  const [schedExpr, setSchedExpr] = useState("0 * * * *");
  const [schedIntervalMs, setSchedIntervalMs] = useState("300000");
  const [schedObjective, setSchedObjective] = useState("");
  const [creatingSched, setCreatingSched] = useState(false);

  const [whName, setWhName] = useState("");
  const [whSecret, setWhSecret] = useState("");
  const [whHeaderKey, setWhHeaderKey] = useState("");
  const [whHeaderVal, setWhHeaderVal] = useState("");
  const [whJsonPath, setWhJsonPath] = useState("");
  const [whJsonVal, setWhJsonVal] = useState("");
  const [whObjective, setWhObjective] = useState("");
  const [creatingWh, setCreatingWh] = useState(false);

  const [pendingDelete, setPendingDelete] = useState<{
    kind: "schedule" | "webhook";
    id: string;
    name: string;
  } | null>(null);

  const submitSchedule = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!schedName.trim() || !schedObjective.trim()) return;
    setCreatingSched(true);
    try {
      const spec =
        schedMode === "cron"
          ? { kind: "cron" as const, expression: schedExpr.trim() }
          : { kind: "everyMs" as const, intervalMs: Math.max(1000, Number(schedIntervalMs) || 60000) };
      await onCreateSchedule({
        name: schedName.trim(),
        spec,
        payload: { kind: "goal.submit", objective: schedObjective.trim() },
        enabled: true,
      });
      setSchedName("");
      setSchedObjective("");
    } finally {
      setCreatingSched(false);
    }
  };

  const submitWebhook = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!whName.trim() || !whSecret.trim() || !whObjective.trim()) return;
    setCreatingWh(true);
    try {
      const headers: Record<string, string> = {};
      if (whHeaderKey.trim() && whHeaderVal.trim()) {
        headers[whHeaderKey.trim()] = whHeaderVal.trim();
      }
      const jsonRules =
        whJsonPath.trim() && whJsonVal.trim()
          ? [
              {
                path: whJsonPath.trim(),
                condition: { op: "equals" as const, value: whJsonVal.trim() },
              },
            ]
          : [];
      await onCreateWebhook({
        name: whName.trim(),
        secret: whSecret.trim(),
        filter: { headers, jsonRules },
        payload: { kind: "goal.submit", objective: whObjective.trim() },
        enabled: true,
      });
      setWhName("");
      setWhSecret("");
      setWhObjective("");
    } finally {
      setCreatingWh(false);
    }
  };

  return (
    <div className="main-scroll">
      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "12px" }}>
        <div>
          <h2 style={{ fontSize: "18px" }}>7×24 Schedules &amp; Webhooks</h2>
          <p className="muted" style={{ fontSize: "13px" }}>
            Durable UTC cron/interval triggers and HMAC-SHA256 pre-filtered webhook endpoints.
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

      <section className="panel" aria-labelledby="schedules-heading">
        <div className="panel-header">
          <h3 id="schedules-heading" style={{ fontSize: "15px" }}>
            Schedules
          </h3>
          <span className="muted num" style={{ fontSize: "12px" }}>
            {schedules.length} total
          </span>
        </div>

        <form onSubmit={submitSchedule} className="form-grid" style={{ marginBottom: "16px" }}>
          <div className="field">
            <label htmlFor="sched-name">Name</label>
            <input
              id="sched-name"
              className="input"
              placeholder="nightly-audit"
              value={schedName}
              onChange={(e) => setSchedName(e.target.value)}
              required
            />
          </div>
          <div className="field">
            <label htmlFor="sched-mode">Type</label>
            <select
              id="sched-mode"
              className="input"
              value={schedMode}
              onChange={(e) => setSchedMode(e.target.value as "cron" | "everyMs")}
            >
              <option value="cron">UTC cron</option>
              <option value="everyMs">Interval (ms)</option>
            </select>
          </div>
          {schedMode === "cron" ? (
            <div className="field">
              <label htmlFor="sched-expr">Cron expression</label>
              <input
                id="sched-expr"
                className="input mono"
                value={schedExpr}
                onChange={(e) => setSchedExpr(e.target.value)}
                required
              />
            </div>
          ) : (
            <div className="field">
              <label htmlFor="sched-ms">Interval (ms)</label>
              <input
                id="sched-ms"
                type="number"
                min={1000}
                className="input mono"
                value={schedIntervalMs}
                onChange={(e) => setSchedIntervalMs(e.target.value)}
                required
              />
            </div>
          )}
          <div className="field">
            <label htmlFor="sched-obj">Objective</label>
            <input
              id="sched-obj"
              className="input"
              placeholder="Check repository health"
              value={schedObjective}
              onChange={(e) => setSchedObjective(e.target.value)}
              required
            />
          </div>
          <div>
            <button type="submit" className="btn btn-primary" disabled={creatingSched}>
              {creatingSched ? "Adding…" : "Add schedule"}
            </button>
          </div>
        </form>

        <div className="table-wrapper" tabIndex={0} role="region" aria-label="Schedules table">
          <table className="data-table">
            <thead>
              <tr>
                <th>Name</th>
                <th>Spec</th>
                <th>Status</th>
                <th>Next fire (UTC)</th>
                <th className="num">Fires</th>
                <th className="num">Action</th>
              </tr>
            </thead>
            <tbody>
              {schedules.length === 0 ? (
                <tr>
                  <td colSpan={6} className="muted" style={{ textAlign: "center", padding: "20px" }}>
                    No schedules configured yet. Add one above to wake the agent automatically.
                  </td>
                </tr>
              ) : (
                schedules.map((s) => (
                  <tr key={s.id}>
                    <th scope="row" style={{ fontWeight: 500 }}>
                      {s.name}
                    </th>
                    <td data-label="Spec" className="mono">
                      {s.spec.kind === "cron" ? s.spec.expression : `${s.spec.intervalMs} ms`}
                    </td>
                    <td data-label="Status">
                      <span className="status-dot-wrap">
                        <span className="status-dot" data-tone={s.enabled ? "ok" : "warn"} />
                        {s.enabled ? "Enabled" : "Paused"}
                      </span>
                    </td>
                    <td data-label="Next fire (UTC)" className="mono">
                      {s.nextFireAt}
                    </td>
                    <td data-label="Fires" className="num">
                      {s.fireCount}
                    </td>
                    <td data-label="Action" className="num">
                      <button
                        type="button"
                        className="btn btn-sm btn-danger"
                        onClick={() => setPendingDelete({ kind: "schedule", id: s.id, name: s.name })}
                      >
                        Delete
                      </button>
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </section>

      <section className="panel" aria-labelledby="webhooks-heading">
        <div className="panel-header">
          <h3 id="webhooks-heading" style={{ fontSize: "15px" }}>
            Webhook triggers
          </h3>
          <span className="muted num" style={{ fontSize: "12px" }}>
            {webhooks.length} total
          </span>
        </div>

        <form onSubmit={submitWebhook} className="form-grid" style={{ marginBottom: "16px" }}>
          <div className="field">
            <label htmlFor="wh-name">Name</label>
            <input
              id="wh-name"
              className="input"
              placeholder="github-pr"
              value={whName}
              onChange={(e) => setWhName(e.target.value)}
              required
            />
          </div>
          <div className="field">
            <label htmlFor="wh-secret">HMAC-SHA256 secret</label>
            <input
              id="wh-secret"
              type="password"
              className="input"
              placeholder="whsec_..."
              value={whSecret}
              onChange={(e) => setWhSecret(e.target.value)}
              required
            />
          </div>
          <div className="field">
            <label htmlFor="wh-hk">Header filter name (optional)</label>
            <input
              id="wh-hk"
              className="input mono"
              placeholder="x-github-event"
              value={whHeaderKey}
              onChange={(e) => setWhHeaderKey(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="wh-hv">Header filter value</label>
            <input
              id="wh-hv"
              className="input mono"
              placeholder="pull_request"
              value={whHeaderVal}
              onChange={(e) => setWhHeaderVal(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="wh-jp">JSON path rule (optional)</label>
            <input
              id="wh-jp"
              className="input mono"
              placeholder="action"
              value={whJsonPath}
              onChange={(e) => setWhJsonPath(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="wh-jv">Expected JSON value</label>
            <input
              id="wh-jv"
              className="input mono"
              placeholder="opened"
              value={whJsonVal}
              onChange={(e) => setWhJsonVal(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="wh-obj">Objective</label>
            <input
              id="wh-obj"
              className="input"
              placeholder="Review pull request"
              value={whObjective}
              onChange={(e) => setWhObjective(e.target.value)}
              required
            />
          </div>
          <div>
            <button type="submit" className="btn btn-primary" disabled={creatingWh}>
              {creatingWh ? "Creating…" : "Add webhook"}
            </button>
          </div>
        </form>

        <div className="table-wrapper" tabIndex={0} role="region" aria-label="Webhooks table">
          <table className="data-table">
            <thead>
              <tr>
                <th>Name</th>
                <th>Pre-filter</th>
                <th>Status</th>
                <th>Endpoint ID</th>
                <th className="num">Action</th>
              </tr>
            </thead>
            <tbody>
              {webhooks.length === 0 ? (
                <tr>
                  <td colSpan={5} className="muted" style={{ textAlign: "center", padding: "20px" }}>
                    No webhook triggers configured yet.
                  </td>
                </tr>
              ) : (
                webhooks.map((w) => {
                  const headerCount = Object.keys(w.filter.headers ?? {}).length;
                  const ruleCount = (w.filter.jsonRules ?? []).length;
                  return (
                    <tr key={w.id}>
                      <th scope="row" style={{ fontWeight: 500 }}>
                        {w.name}
                      </th>
                      <td data-label="Pre-filter">
                        {headerCount} headers · {ruleCount} JSON rules
                      </td>
                      <td data-label="Status">
                        <span className="status-dot-wrap">
                          <span className="status-dot" data-tone={w.enabled ? "ok" : "warn"} />
                          {w.enabled ? "Enabled" : "Disabled"}
                        </span>
                      </td>
                      <td data-label="Endpoint ID" className="mono">
                        /v1/webhooks/{w.id.slice(0, 8)}…
                      </td>
                      <td data-label="Action" className="num">
                        <button
                          type="button"
                          className="btn btn-sm btn-danger"
                          onClick={() => setPendingDelete({ kind: "webhook", id: w.id, name: w.name })}
                        >
                          Delete
                        </button>
                      </td>
                    </tr>
                  );
                })
              )}
            </tbody>
          </table>
        </div>
      </section>

      <ConfirmDialog
        open={pendingDelete !== null}
        title={`Delete ${pendingDelete?.kind ?? "item"}?`}
        description={`Remove "${pendingDelete?.name ?? ""}" permanently. Future events will no longer wake the agent.`}
        confirmLabel="Delete"
        destructive
        onCancel={() => setPendingDelete(null)}
        onConfirm={() => {
          const item = pendingDelete;
          setPendingDelete(null);
          if (!item) return;
          if (item.kind === "schedule") {
            void onDeleteSchedule(item.id);
          } else {
            void onDeleteWebhook(item.id);
          }
        }}
      />
    </div>
  );
}
