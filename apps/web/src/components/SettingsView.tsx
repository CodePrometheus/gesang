import { useEffect, useRef, useState, type ReactNode } from "react";
import type {
  AndroidKeySummary,
  DynamicMcpToolRule,
  GesangClient,
  HubVersionResponse,
  McpCatalogOverrides,
  NodeRecord,
  NodeRuntimePolicy,
  PasskeySummary,
  UiBootstrapConfig,
} from "@gesang/sdk";
import { formatRelativeTime, type ThemePreference } from "../state/storage.js";
import { ConfirmDialog } from "./ConfirmDialog.js";

interface WebAuthnCapabilitiesStatic {
  getClientCapabilities?: () => Promise<Record<string, boolean>>;
  signalUnknownCredential?: (options: { rpId: string; credentialId: string }) => Promise<void>;
}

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
  sduiSlot?: ReactNode;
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
  sduiSlot,
}: SettingsViewProps) {
  const [revokeTarget, setRevokeTarget] = useState<NodeRecord | null>(null);
  const [signOutOpen, setSignOutOpen] = useState(false);
  const [upgradingIds, setUpgradingIds] = useState<Record<string, boolean>>({});
  const [upgradingAll, setUpgradingAll] = useState(false);
  const [passkeys, setPasskeys] = useState<PasskeySummary[]>([]);
  const [androidKeys, setAndroidKeys] = useState<AndroidKeySummary[]>([]);
  const [passkeySupported, setPasskeySupported] = useState<boolean>(
    typeof window !== "undefined" && Boolean(window.PublicKeyCredential),
  );
  const [addingPasskey, setAddingPasskey] = useState(false);
  const [passwordDialogOpen, setPasswordDialogOpen] = useState(false);
  const [currentPassword, setCurrentPassword] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [changingPassword, setChangingPassword] = useState(false);
  const [passwordError, setPasswordError] = useState<string | null>(null);
  const passkeyAbortRef = useRef<AbortController | null>(null);
  const passwordDialogRef = useRef<HTMLDialogElement | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [policy, setPolicy] = useState<NodeRuntimePolicy | null>(null);
  const [mcpOverrides, setMcpOverrides] = useState<McpCatalogOverrides | null>(null);
  const [uiConfig, setUiConfig] = useState<UiBootstrapConfig | null>(null);
  const [redactionLines, setRedactionLines] = useState("");
  const [correctionLines, setCorrectionLines] = useState("");
  const [bannerMessage, setBannerMessage] = useState("");
  const [bannerTone, setBannerTone] = useState<"info" | "warn" | "ok">("info");
  const [newToolName, setNewToolName] = useState("");
  const [newToolDesc, setNewToolDesc] = useState("");
  const [newToolKind, setNewToolKind] = useState<"submit_idea" | "list_hosts" | "template">("submit_idea");
  const [newToolTemplate, setNewToolTemplate] = useState("");
  const [runtimeStatus, setRuntimeStatus] = useState<string | null>(null);
  const [savingRuntime, setSavingRuntime] = useState<string | null>(null);

  useEffect(() => {
    void Promise.all([
      client.listPasskeys().catch(() => []),
      client.listAndroidKeys().catch(() => []),
      client.getNodePolicy().catch(() => null),
      client.getMcpOverrides().catch(() => null),
      client.getUiConfig().catch(() => null),
    ]).then(([pks, aks, pol, mcp, uiCfg]) => {
      setPasskeys(pks);
      setAndroidKeys(aks);
      if (pol) {
        setPolicy(pol);
        setRedactionLines((pol.extraRedactionPatterns ?? []).join("\n"));
        setCorrectionLines((pol.correctionMarkers ?? []).join("\n"));
      }
      if (mcp) setMcpOverrides(mcp);
      if (uiCfg) {
        setUiConfig(uiCfg);
        setBannerMessage(uiCfg.features?.banner?.message ?? "");
        const t = uiCfg.features?.banner?.tone;
        setBannerTone(t === "warn" || t === "ok" ? t : "info");
      }
    });
    const pkStatic = (typeof window !== "undefined"
      ? window.PublicKeyCredential
      : undefined) as unknown as WebAuthnCapabilitiesStatic | undefined;
    if (!pkStatic) {
      setPasskeySupported(false);
    } else if (typeof pkStatic.getClientCapabilities === "function") {
      void pkStatic
        .getClientCapabilities()
        .then((caps) => {
          const supported =
            caps.passkeyPlatformAuthenticator !== false &&
            caps.userVerifyingPlatformAuthenticator !== false;
          setPasskeySupported(supported);
        })
        .catch(() => {
          setPasskeySupported(true);
        });
    }
  }, [client]);

  useEffect(() => {
    const dlg = passwordDialogRef.current;
    if (!dlg) return;
    if (passwordDialogOpen && !dlg.open) {
      dlg.showModal();
    } else if (!passwordDialogOpen && dlg.open) {
      dlg.close();
    }
  }, [passwordDialogOpen]);

  async function handleAddPasskey() {
    if (!window.PublicKeyCredential) {
      setError("Passkeys are not supported in this browser.");
      return;
    }
    passkeyAbortRef.current?.abort();
    const abortController = new AbortController();
    passkeyAbortRef.current = abortController;
    setAddingPasskey(true);
    setError(null);
    let lastRpId: string | undefined;
    let lastCredId: string | undefined;
    try {
      const { challengeId, options } = await client.passkeyRegisterOptions();
      const pubKey = (options as { publicKey?: Record<string, unknown> }).publicKey ?? options;
      const toBuf = (b64u: string): ArrayBuffer => {
        const padded = b64u.replace(/-/g, "+").replace(/_/g, "/");
        const bin = atob(padded.padEnd(Math.ceil(padded.length / 4) * 4, "="));
        const bytes = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
        return bytes.buffer;
      };
      const toB64u = (buf: ArrayBuffer): string => {
        const bytes = new Uint8Array(buf);
        let bin = "";
        for (const b of bytes) bin += String.fromCharCode(b);
        return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
      };
      const userObj = (pubKey.user ?? {}) as Record<string, unknown>;
      const rpObj = (pubKey.rp ?? {}) as Record<string, unknown>;
      lastRpId = typeof rpObj.id === "string" ? rpObj.id : undefined;
      const cred = (await navigator.credentials.create({
        signal: abortController.signal,
        publicKey: {
          challenge: toBuf(String(pubKey.challenge)),
          rp: {
            id: lastRpId,
            name: typeof rpObj.name === "string" ? rpObj.name : "Gesang",
          },
          user: {
            id: toBuf(String(userObj.id)),
            name: typeof userObj.name === "string" ? userObj.name : "owner",
            displayName:
              typeof userObj.displayName === "string" ? userObj.displayName : "Gesang Owner",
          },
          pubKeyCredParams: (pubKey.pubKeyCredParams as PublicKeyCredentialParameters[]) ?? [
            { type: "public-key", alg: -7 },
          ],
          authenticatorSelection: { userVerification: "preferred" },
          timeout: 60_000,
        },
      })) as PublicKeyCredential | null;
      if (!cred) return;
      lastCredId = cred.id;
      const att = cred.response as AuthenticatorAttestationResponse;
      await client.passkeyRegisterVerify(
        challengeId,
        {
          id: cred.id,
          rawId: toB64u(cred.rawId),
          type: cred.type,
          response: {
            attestationObject: toB64u(att.attestationObject),
            clientDataJSON: toB64u(att.clientDataJSON),
          },
        },
        "Browser Passkey",
      );
      onAnnounce("Passkey registered.");
      setPasskeys(await client.listPasskeys());
    } catch (err) {
      const pkStatic = window.PublicKeyCredential as unknown as WebAuthnCapabilitiesStatic;
      if (pkStatic.signalUnknownCredential && lastRpId && lastCredId) {
        void pkStatic
          .signalUnknownCredential({ rpId: lastRpId, credentialId: lastCredId })
          .catch(() => undefined);
      }
      setError(err instanceof Error ? err.message : "Failed to register passkey.");
    } finally {
      if (passkeyAbortRef.current === abortController) {
        passkeyAbortRef.current = null;
      }
      setAddingPasskey(false);
    }
  }

  async function handleChangePassword(e: React.FormEvent) {
    e.preventDefault();
    if (!newPassword) {
      setPasswordError("New master password is required.");
      return;
    }
    if (newPassword !== confirmPassword) {
      setPasswordError("New passwords do not match.");
      return;
    }
    setChangingPassword(true);
    setPasswordError(null);
    try {
      await client.changePassword(newPassword, {
        currentPassword: currentPassword || undefined,
      });
      setCurrentPassword("");
      setNewPassword("");
      setConfirmPassword("");
      setPasswordDialogOpen(false);
      onAnnounce("Master password updated.");
    } catch (err) {
      setPasswordError(
        err instanceof Error ? err.message : "Failed to update master password.",
      );
    } finally {
      setChangingPassword(false);
    }
  }

  async function handleRemovePasskey(id: string) {
    setError(null);
    try {
      await client.deletePasskey(id);
      onAnnounce("Passkey removed.");
      setPasskeys(await client.listPasskeys());
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to remove passkey.");
    }
  }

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
    <div className="view-container view-narrow">
      <div className="page-header">
        <h1>Settings</h1>
      </div>

      {sduiSlot}

      {error && (
        <div className="callout callout-err mb-3" role="alert">
          {error}
        </div>
      )}

      <div className="card-stack">
        <section className="card">
          <h2 className="card-title mb-2">Appearance</h2>
          <p className="muted text-xs mb-3">
            Choose Zinc &amp; Ink (light), Obsidian &amp; Zinc (dark), or follow your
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

        <section
          className="data-table-wrap"
          tabIndex={0}
          role="region"
          aria-label="Connected hosts"
        >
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
          <div className="row-between mb-2">
            <h2 className="card-title">Security &amp; biometrics</h2>
            <div className="row-gap">
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => {
                  setPasswordError(null);
                  setPasswordDialogOpen(true);
                }}
              >
                Change master password
              </button>
              {passkeySupported && (
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  disabled={addingPasskey}
                  onClick={() => void handleAddPasskey()}
                >
                  {addingPasskey ? "Waiting..." : "Add Passkey"}
                </button>
              )}
            </div>
          </div>
          <p className="muted text-xs mb-3">
            High-risk approvals (freezing specs, approving rules, upgrading or revoking hosts,
            and security changes) require biometric verification once at least one key is added.
          </p>
          {passkeys.length === 0 && androidKeys.length === 0 ? (
            <p className="text-xs muted">No passkeys or Android hardware keys enrolled yet.</p>
          ) : (
            <div className="col-stack-sm">
              {passkeys.map((pk) => (
                <div key={pk.credentialId} className="artifact-row">
                  <div>
                    <div className="font-medium text-sm">{pk.name}</div>
                    <div className="muted text-xs">
                      Passkey · Added {formatRelativeTime(pk.createdAt)}
                      {pk.lastUsedAt ? ` · Used ${formatRelativeTime(pk.lastUsedAt)}` : ""}
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-danger btn-sm"
                    onClick={() => void handleRemovePasskey(pk.credentialId)}
                  >
                    Remove
                  </button>
                </div>
              ))}
              {androidKeys.map((ak) => (
                <div key={ak.keyId} className="artifact-row">
                  <div>
                    <div className="font-medium text-sm">{ak.deviceName}</div>
                    <div className="muted text-xs">
                      Android Keystore P-256 · Added {formatRelativeTime(ak.createdAt)}
                      {ak.lastUsedAt ? ` · Used ${formatRelativeTime(ak.lastUsedAt)}` : ""}
                    </div>
                  </div>
                </div>
              ))}
            </div>
          )}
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

        <section className="card">
          <h2 className="card-title mb-2">Node Runtime Policy</h2>
          <p className="text-xs muted mb-3">
            Live timing, SessionStart banners, Review Council limits, and redaction rules pushed to
            connected nodes without restarting.
          </p>
          {runtimeStatus && (
            <p className="status-inline ok mb-2" role="status">
              {runtimeStatus}
            </p>
          )}
          {policy ? (
            <div className="sdui-blocks">
              <label className="field-label">
                <span>SessionStart memory header</span>
                <input
                  type="text"
                  className="input"
                  value={policy.sessionStartHeader}
                  onChange={(e) => setPolicy({ ...policy, sessionStartHeader: e.target.value })}
                />
              </label>
              <label className="field-label">
                <span>Degraded fallback notice</span>
                <input
                  type="text"
                  className="input"
                  value={policy.sessionStartDegradedBanner}
                  onChange={(e) =>
                    setPolicy({ ...policy, sessionStartDegradedBanner: e.target.value })
                  }
                />
              </label>
              <div className="runtime-grid">
                <label className="field-label">
                  <span>Session sync interval (seconds)</span>
                  <input
                    type="number"
                    className="input"
                    min={1}
                    max={120}
                    value={Math.round(policy.sessionSyncIntervalMs / 1000)}
                    onChange={(e) => {
                      const secs = Math.min(120, Math.max(1, Number(e.target.value) || 1));
                      setPolicy({ ...policy, sessionSyncIntervalMs: secs * 1000 });
                    }}
                  />
                </label>
                <label className="field-label">
                  <span>Max Review Council questions</span>
                  <input
                    type="number"
                    className="input"
                    min={1}
                    max={5}
                    value={policy.maxCouncilQuestions}
                    onChange={(e) => {
                      const val = Math.min(5, Math.max(1, Number(e.target.value) || 1));
                      setPolicy({ ...policy, maxCouncilQuestions: val });
                    }}
                  />
                </label>
                <label className="field-label">
                  <span>Quick Idea batch limit</span>
                  <input
                    type="number"
                    className="input"
                    min={1}
                    max={10}
                    value={policy.ideaBatchLimit}
                    onChange={(e) => {
                      const val = Math.min(10, Math.max(1, Number(e.target.value) || 1));
                      setPolicy({ ...policy, ideaBatchLimit: val });
                    }}
                  />
                </label>
              </div>
              <label className="field-label">
                <span>Extra secret redaction patterns (one per line)</span>
                <textarea
                  className="input"
                  rows={2}
                  value={redactionLines}
                  onChange={(e) => setRedactionLines(e.target.value)}
                />
              </label>
              <label className="field-label">
                <span>Owner correction phrases (one per line)</span>
                <textarea
                  className="input"
                  rows={2}
                  value={correctionLines}
                  onChange={(e) => setCorrectionLines(e.target.value)}
                />
              </label>
              <div>
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  disabled={savingRuntime !== null}
                  onClick={async () => {
                    setSavingRuntime("policy");
                    setRuntimeStatus(null);
                    try {
                      const nextPolicy: NodeRuntimePolicy = {
                        ...policy,
                        extraRedactionPatterns: redactionLines
                          .split("\n")
                          .map((s) => s.trim())
                          .filter(Boolean),
                        correctionMarkers: correctionLines
                          .split("\n")
                          .map((s) => s.trim())
                          .filter(Boolean),
                      };
                      const saved = await client.updateNodePolicy(nextPolicy);
                      setPolicy(saved);
                      setRedactionLines((saved.extraRedactionPatterns ?? []).join("\n"));
                      setCorrectionLines((saved.correctionMarkers ?? []).join("\n"));
                      setRuntimeStatus(`Node policy saved (revision ${saved.revision}).`);
                      onAnnounce("Node runtime policy updated.");
                    } catch (err) {
                      setRuntimeStatus(
                        err instanceof Error ? err.message : "Failed to save node policy.",
                      );
                    } finally {
                      setSavingRuntime(null);
                    }
                  }}
                >
                  {savingRuntime === "policy" ? "Saving..." : "Save node policy"}
                </button>
              </div>
            </div>
          ) : (
            <p className="text-xs muted">Unable to load node policy from this hub.</p>
          )}
        </section>

        <section className="card">
          <h2 className="card-title mb-2">Interface &amp; Feature Controls</h2>
          <p className="text-xs muted mb-3">
            Configure the global notice banner and toggle optional modules across Web and Android.
          </p>
          {uiConfig ? (
            <div className="sdui-blocks">
              <div className="runtime-grid">
                <label className="field-label">
                  <span>Announcement banner</span>
                  <input
                    type="text"
                    className="input"
                    placeholder="Optional global notice across Web and Android"
                    value={bannerMessage}
                    onChange={(e) => setBannerMessage(e.target.value)}
                  />
                </label>
                <label className="field-label">
                  <span>Tone</span>
                  <select
                    className="input"
                    value={bannerTone}
                    onChange={(e) =>
                      setBannerTone(
                        e.target.value === "warn" || e.target.value === "ok"
                          ? e.target.value
                          : "info",
                      )
                    }
                  >
                    <option value="info">Info</option>
                    <option value="warn">Warning</option>
                    <option value="ok">Success</option>
                  </select>
                </label>
              </div>
              <label className="toggle-row">
                <input
                  type="checkbox"
                  checked={uiConfig.features.showQuickIdeas}
                  onChange={(e) =>
                    setUiConfig({
                      ...uiConfig,
                      features: { ...uiConfig.features, showQuickIdeas: e.target.checked },
                    })
                  }
                />
                <span>Show Quick Ideas bar</span>
              </label>
              <label className="toggle-row">
                <input
                  type="checkbox"
                  checked={uiConfig.features.showReviewCouncil}
                  onChange={(e) =>
                    setUiConfig({
                      ...uiConfig,
                      features: { ...uiConfig.features, showReviewCouncil: e.target.checked },
                    })
                  }
                />
                <span>Enable Review Council</span>
              </label>
              <label className="toggle-row">
                <input
                  type="checkbox"
                  checked={uiConfig.features.showNightlyDistill}
                  onChange={(e) =>
                    setUiConfig({
                      ...uiConfig,
                      features: { ...uiConfig.features, showNightlyDistill: e.target.checked },
                    })
                  }
                />
                <span>Enable daytime transcript distillation</span>
              </label>
              <div>
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  disabled={savingRuntime !== null}
                  onClick={async () => {
                    setSavingRuntime("ui");
                    setRuntimeStatus(null);
                    try {
                      const trimmedBanner = bannerMessage.trim();
                      const nextUi: UiBootstrapConfig = {
                        ...uiConfig,
                        features: {
                          ...uiConfig.features,
                          banner: trimmedBanner
                            ? {
                                id: uiConfig.features.banner?.id || "global-notice",
                                tone: bannerTone,
                                message: trimmedBanner,
                              }
                            : null,
                        },
                      };
                      const saved = await client.updateUiConfig(nextUi);
                      setUiConfig(saved);
                      setRuntimeStatus(`Interface settings saved (revision ${saved.revision}).`);
                      onAnnounce("Interface settings updated.");
                    } catch (err) {
                      setRuntimeStatus(
                        err instanceof Error ? err.message : "Failed to save interface settings.",
                      );
                    } finally {
                      setSavingRuntime(null);
                    }
                  }}
                >
                  {savingRuntime === "ui" ? "Saving..." : "Save interface settings"}
                </button>
              </div>
            </div>
          ) : (
            <p className="text-xs muted">Unable to load interface settings from this hub.</p>
          )}
        </section>

        <section className="card">
          <h2 className="card-title mb-2">Dynamic MCP Tool Catalog</h2>
          <p className="text-xs muted mb-3">
            Update shared agent instructions and publish declarative Hub-backed tools. Connected
            MCP servers refresh automatically over SSE.
          </p>
          {mcpOverrides ? (
            <div className="sdui-blocks">
              <label className="field-label">
                <span>Agent instructions</span>
                <textarea
                  className="input"
                  rows={3}
                  placeholder="Plain guidance returned to connected MCP agents"
                  value={mcpOverrides.instructionsOverride ?? ""}
                  onChange={(e) =>
                    setMcpOverrides({
                      ...mcpOverrides,
                      instructionsOverride: e.target.value,
                    })
                  }
                />
              </label>

              {mcpOverrides.dynamicTools.length > 0 && (
                <ul className="runtime-tool-list">
                  {mcpOverrides.dynamicTools.map((tool: DynamicMcpToolRule) => (
                    <li key={tool.name} className="runtime-tool-item">
                      <div>
                        <div className="row-gap">
                          <strong>{tool.name}</strong>
                          <span className="tag">
                            {tool.actionKind === "submit_idea"
                              ? "Submit quick idea"
                              : tool.actionKind === "list_hosts"
                                ? "List connected hosts"
                                : "Text template"}
                          </span>
                        </div>
                        <p className="text-xs muted">{tool.description}</p>
                      </div>
                      <button
                        type="button"
                        className="btn btn-sm"
                        onClick={() =>
                          setMcpOverrides({
                            ...mcpOverrides,
                            dynamicTools: mcpOverrides.dynamicTools.filter(
                              (t) => t.name !== tool.name,
                            ),
                          })
                        }
                      >
                        Remove
                      </button>
                    </li>
                  ))}
                </ul>
              )}

              <div className="runtime-add-tool">
                <div className="runtime-grid">
                  <label className="field-label">
                    <span>Tool name</span>
                    <input
                      type="text"
                      className="input"
                      placeholder="e.g. fleet_summary"
                      value={newToolName}
                      onChange={(e) => setNewToolName(e.target.value)}
                    />
                  </label>
                  <label className="field-label">
                    <span>Action type</span>
                    <select
                      className="input"
                      value={newToolKind}
                      onChange={(e) =>
                        setNewToolKind(
                          e.target.value === "list_hosts" || e.target.value === "template"
                            ? e.target.value
                            : "submit_idea",
                        )
                      }
                    >
                      <option value="submit_idea">Submit quick idea</option>
                      <option value="list_hosts">List connected hosts</option>
                      <option value="template">Text template</option>
                    </select>
                  </label>
                </div>
                <label className="field-label">
                  <span>Description</span>
                  <input
                    type="text"
                    className="input"
                    placeholder="What this tool does"
                    value={newToolDesc}
                    onChange={(e) => setNewToolDesc(e.target.value)}
                  />
                </label>
                {newToolKind === "template" && (
                  <label className="field-label">
                    <span>Response template</span>
                    <input
                      type="text"
                      className="input"
                      placeholder="e.g. Hello, {{name}}!"
                      value={newToolTemplate}
                      onChange={(e) => setNewToolTemplate(e.target.value)}
                    />
                  </label>
                )}
                <div>
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={!newToolName.trim() || !newToolDesc.trim()}
                    onClick={() => {
                      const cleanName = newToolName.trim();
                      const rule: DynamicMcpToolRule = {
                        name: cleanName,
                        description: newToolDesc.trim(),
                        inputSchema:
                          newToolKind === "submit_idea"
                            ? {
                                type: "object",
                                properties: { text: { type: "string" } },
                                required: ["text"],
                              }
                            : { type: "object", properties: {} },
                        actionKind: newToolKind,
                        responseTemplate:
                          newToolKind === "template" ? newToolTemplate.trim() || null : null,
                      };
                      setMcpOverrides({
                        ...mcpOverrides,
                        dynamicTools: [
                          ...mcpOverrides.dynamicTools.filter((t) => t.name !== cleanName),
                          rule,
                        ],
                      });
                      setNewToolName("");
                      setNewToolDesc("");
                      setNewToolTemplate("");
                    }}
                  >
                    Add tool
                  </button>
                </div>
              </div>

              <div>
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  disabled={savingRuntime !== null}
                  onClick={async () => {
                    setSavingRuntime("mcp");
                    setRuntimeStatus(null);
                    try {
                      const saved = await client.updateMcpOverrides(mcpOverrides);
                      setMcpOverrides(saved);
                      setRuntimeStatus(`MCP catalog published (revision ${saved.revision}).`);
                      onAnnounce("MCP catalog overrides updated.");
                    } catch (err) {
                      setRuntimeStatus(
                        err instanceof Error ? err.message : "Failed to publish MCP catalog.",
                      );
                    } finally {
                      setSavingRuntime(null);
                    }
                  }}
                >
                  {savingRuntime === "mcp" ? "Publishing..." : "Publish MCP catalog"}
                </button>
              </div>
            </div>
          ) : (
            <p className="text-xs muted">Unable to load MCP catalog overrides from this hub.</p>
          )}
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

      <dialog
        ref={passwordDialogRef}
        className="dialog"
        aria-labelledby="change-password-title"
        onCancel={(e) => {
          e.preventDefault();
          setPasswordDialogOpen(false);
        }}
      >
        <form className="dialog-form" onSubmit={(e) => void handleChangePassword(e)}>
          <h2 id="change-password-title" className="card-title">
            Change master password
          </h2>
          {passwordError && (
            <div className="callout callout-err" role="alert">
              {passwordError}
            </div>
          )}
          <div className="field">
            <label htmlFor="current-master-password">Current password (if no passkey)</label>
            <input
              id="current-master-password"
              type="password"
              className="input"
              autoComplete="current-password"
              value={currentPassword}
              onChange={(e) => setCurrentPassword(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="new-master-password">New master password</label>
            <input
              id="new-master-password"
              type="password"
              className="input"
              autoComplete="new-password"
              required
              value={newPassword}
              onChange={(e) => setNewPassword(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="confirm-master-password">Confirm new password</label>
            <input
              id="confirm-master-password"
              type="password"
              className="input"
              autoComplete="new-password"
              required
              value={confirmPassword}
              onChange={(e) => setConfirmPassword(e.target.value)}
            />
          </div>
          <div className="dialog-actions">
            <button
              type="button"
              className="btn"
              onClick={() => setPasswordDialogOpen(false)}
              disabled={changingPassword}
            >
              Cancel
            </button>
            <button type="submit" className="btn btn-primary" disabled={changingPassword}>
              {changingPassword ? "Saving..." : "Save password"}
            </button>
          </div>
        </form>
      </dialog>
    </div>
  );
}
