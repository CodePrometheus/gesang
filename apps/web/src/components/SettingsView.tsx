import { useEffect, useRef, useState } from "react";
import type {
  AndroidKeySummary,
  GesangClient,
  HubVersionResponse,
  NodeRecord,
  PasskeySummary,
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

  useEffect(() => {
    void Promise.all([
      client.listPasskeys().catch(() => []),
      client.listAndroidKeys().catch(() => []),
    ]).then(([pks, aks]) => {
      setPasskeys(pks);
      setAndroidKeys(aks);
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
