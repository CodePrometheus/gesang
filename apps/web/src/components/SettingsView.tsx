import { useState } from "react";
import type { GesangClient, HubVersionResponse, NodeRecord } from "@gesang/sdk";
import { formatRelativeTime, type ThemePreference } from "../state/storage.js";
import { ConfirmDialog } from "./ConfirmDialog.js";

interface SettingsViewProps {
  client: GesangClient;
  baseUrl: string;
  sseState: "live" | "reconnecting" | "offline";
  nodes: NodeRecord[];
  hubVersion?: HubVersionResponse | null;
  themePref: ThemePreference;
  systemScheme: "light" | "dark";
  onChangeTheme: (pref: ThemePreference) => void;
  onRefresh: () => Promise<void>;
  onSwitchHub: () => void;
  onSignOut: () => void;
  onAnnounce: (message: string) => void;
}

export function SettingsView({
  client,
  baseUrl,
  sseState,
  nodes,
  hubVersion,
  themePref,
  systemScheme,
  onChangeTheme,
  onRefresh,
  onSwitchHub,
  onSignOut,
  onAnnounce,
}: SettingsViewProps) {
  const [revokeTarget, setRevokeTarget] = useState<NodeRecord | null>(null);
  const [signOutOpen, setSignOutOpen] = useState(false);
  const [upgradingIds, setUpgradingIds] = useState<Record<string, boolean>>({});
  const [upgradingAll, setUpgradingAll] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const targetNodeVersion = hubVersion?.latestNodeVersion ?? hubVersion?.serverVersion ?? null;
  const hasOutdatedNodes =
    targetNodeVersion !== null &&
    nodes.some((n) => n.status === "online" && n.version !== targetNodeVersion);

  async function handleUpgradeNode(node: NodeRecord) {
    setError(null);
    setUpgradingIds((prev) => ({ ...prev, [node.nodeId]: true }));
    try {
      await client.upgradeNode(node.nodeId, targetNodeVersion ?? undefined);
      onAnnounce(`Upgrade dispatched to ${node.name}.`);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to dispatch upgrade.");
    } finally {
      setUpgradingIds((prev) => ({ ...prev, [node.nodeId]: false }));
    }
  }

  async function handleUpgradeAll() {
    setError(null);
    setUpgradingAll(true);
    try {
      const res = await client.upgradeAllNodes(targetNodeVersion ?? undefined);
      onAnnounce(`Upgrade dispatched to ${res.dispatchedNodeIds.length} host(s).`);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to dispatch upgrade.");
    } finally {
      setUpgradingAll(false);
    }
  }

  async function handleRevokeNode() {
    if (!revokeTarget) return;
    const target = revokeTarget;
    setRevokeTarget(null);
    setError(null);
    try {
      await client.revokeNode(target.nodeId);
      onAnnounce(`Revoked host ${target.name}.`);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to revoke host.");
    }
  }

  return (
    <div className="view-container">
      <div className="page-header">
        <h1>Settings</h1>
      </div>

      {error && (
        <div className="callout callout-err mb-3" role="alert">
          {error}
        </div>
      )}

      <div className="card-stack">
        <section className="card">
          <h2 className="card-title mb-2">Appearance</h2>
          <p className="muted text-xs mb-3">
            Choose Warm Paper &amp; Ink (light), Graphite &amp; Warm Chalk (dark), or follow your
            operating system.
          </p>
          <div className="segmented" role="radiogroup" aria-label="Color theme">
            <button
              type="button"
              role="radio"
              aria-checked={themePref === "system"}
              className={themePref === "system" ? "active" : ""}
              onClick={() => onChangeTheme("system")}
            >
              System (Currently {systemScheme})
            </button>
            <button
              type="button"
              role="radio"
              aria-checked={themePref === "light"}
              className={themePref === "light" ? "active" : ""}
              onClick={() => onChangeTheme("light")}
            >
              Light
            </button>
            <button
              type="button"
              role="radio"
              aria-checked={themePref === "dark"}
              className={themePref === "dark" ? "active" : ""}
              onClick={() => onChangeTheme("dark")}
            >
              Dark
            </button>
          </div>
        </section>

        <section className="data-table-wrap">
          {hasOutdatedNodes && (
            <div className="row-between p-3">
              <span className="text-xs muted">
                Target host version: <span className="mono">{targetNodeVersion}</span>
              </span>
              <button
                type="button"
                className="btn btn-primary btn-sm"
                disabled={upgradingAll}
                onClick={() => void handleUpgradeAll()}
              >
                {upgradingAll ? "Upgrading..." : "Upgrade all outdated hosts"}
              </button>
            </div>
          )}
          <table className="data-table">
            <caption>Connected hosts ({nodes.length})</caption>
            <thead>
              <tr>
                <th scope="col">Host</th>
                <th scope="col">Status</th>
                <th scope="col">Version</th>
                <th scope="col">OS</th>
                <th scope="col">Tags</th>
                <th scope="col" className="num">Sessions</th>
                <th scope="col">Last seen</th>
                <th scope="col">Action</th>
              </tr>
            </thead>
            <tbody>
              {nodes.length === 0 ? (
                <tr>
                  <td colSpan={8} className="muted">
                    No hosts enrolled yet.
                  </td>
                </tr>
              ) : (
                nodes.map((node) => {
                  const isOutdated =
                    targetNodeVersion !== null && node.version !== targetNodeVersion;
                  const nodeUpgrading =
                    Boolean(upgradingIds[node.nodeId]) ||
                    node.upgradeStatus === "dispatched" ||
                    node.upgradeStatus === "downloading" ||
                    node.upgradeStatus === "restarting";
                  return (
                    <tr key={node.nodeId}>
                      <td className="font-medium">{node.name}</td>
                      <td>
                        <span className="row-gap">
                          <span
                            className={
                              node.status === "online" ? "status-dot ok" : "status-dot"
                            }
                          />
                          <span>{node.status === "online" ? "Online" : "Offline"}</span>
                        </span>
                      </td>
                      <td>
                        <span className="row-gap">
                          <span className="mono text-xs">v{node.version}</span>
                          {!isOutdated && targetNodeVersion !== null && (
                            <span className="tag tag-ok">Up to date</span>
                          )}
                          {isOutdated && nodeUpgrading && (
                            <span className="tag tag-warn">Upgrading...</span>
                          )}
                        </span>
                      </td>
                      <td>{node.os === "macos" ? "macOS" : "Linux"}</td>
                      <td>{node.tags.length > 0 ? node.tags.join(", ") : "—"}</td>
                      <td className="num tabular">{node.activeSessionCount}</td>
                      <td className="tabular muted">{formatRelativeTime(node.lastSeenAt)}</td>
                      <td>
                        <div className="row-gap">
                          {isOutdated && node.status === "online" && (
                            <button
                              type="button"
                              className="btn btn-primary btn-sm"
                              disabled={nodeUpgrading}
                              onClick={() => void handleUpgradeNode(node)}
                            >
                              {nodeUpgrading
                                ? "Upgrading..."
                                : `Update to v${targetNodeVersion}`}
                            </button>
                          )}
                          <button
                            type="button"
                            className="btn btn-danger btn-sm"
                            aria-label={`Revoke ${node.name}`}
                            onClick={() => setRevokeTarget(node)}
                          >
                            Revoke
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                })
              )}
            </tbody>
          </table>
        </section>

        <section className="card">
          <h2 className="card-title mb-2">Hub connection</h2>
          <p className="text-sm secondary mb-2">
            Endpoint: <span className="mono">{baseUrl || window.location.origin}</span>
          </p>
          <p className="text-xs muted mb-3">
            <span
              className={
                sseState === "live"
                  ? "status-dot ok"
                  : sseState === "reconnecting"
                    ? "status-dot warn"
                    : "status-dot err"
              }
            />{" "}
            Hub event stream:{" "}
            {sseState === "live"
              ? "Live"
              : sseState === "reconnecting"
                ? "Reconnecting..."
                : "Offline"}
          </p>
          <div className="row-gap">
            <button type="button" className="btn" onClick={onSwitchHub}>
              Switch Hub / Reconnect
            </button>
            <button
              type="button"
              className="btn btn-danger"
              onClick={() => setSignOutOpen(true)}
            >
              Sign out
            </button>
          </div>
        </section>
      </div>

      <ConfirmDialog
        open={revokeTarget !== null}
        title="Revoke host node"
        description={
          revokeTarget
            ? `Revoke "${revokeTarget.name}"? Its active WebSocket tunnel will be closed immediately and its node token invalidated.`
            : ""
        }
        confirmLabel="Revoke"
        destructive
        onConfirm={() => void handleRevokeNode()}
        onCancel={() => setRevokeTarget(null)}
      />

      <ConfirmDialog
        open={signOutOpen}
        title="Sign out"
        description="Remove the stored bearer token from this browser session?"
        confirmLabel="Sign out"
        destructive
        onConfirm={() => {
          setSignOutOpen(false);
          onSignOut();
        }}
        onCancel={() => setSignOutOpen(false)}
      />
    </div>
  );
}
