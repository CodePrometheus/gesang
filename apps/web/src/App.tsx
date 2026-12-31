import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  GesangClient,
  type ConversationState,
  type CorrectionKind,
  type DecisionCardView,
  type GoalSnapshot,
  type HeldChange,
  type HubVersionResponse,
  type LineageDocRecord,
  type LoopChange,
  type LoopSettings,
  type LoopSettingsPatch,
  type LoopStanding,
  type MemoryRecord,
  type ModelChoice,
  type NodeRecord,
  type PublishedArtifact,
  type RemoteSessionView,
  type Schedule,
  type ScheduleDefinition,
  type SduiActionButton,
  type SessionSnapshot,
  type UiBootstrapView,
  type WebhookTrigger,
  type WebhookTriggerDefinition,
} from "@gesang/sdk";
import { FleetView } from "./components/FleetView.js";
import { InboxView } from "./components/InboxView.js";
import { MemoryView } from "./components/MemoryView.js";
import { RsiView } from "./components/RsiView.js";
import { SchedulesWebhooksView } from "./components/SchedulesWebhooksView.js";
import { SduiCard } from "./components/SduiBlocks.js";
import { SettingsView } from "./components/SettingsView.js";
import { SignInView } from "./components/SignInView.js";
import { WorkspaceView } from "./components/WorkspaceView.js";
import {
  applyThemePreference,
  clearConnection,
  getRenderedScheme,
  getThemePreference,
  loadConnection,
  permissionTierToMode,
  saveConnection,
  shouldPersistDraft,
  type ThemePreference,
  type UiPermissionTier,
} from "./state/storage.js";

type PrimaryTab = "inbox" | "fleet" | "memory" | "cloud" | "settings";
type CloudSubTab = "goals" | "automation" | "rsi";

export function App() {
  const initialConn = useMemo(() => loadConnection(), []);
  const [baseUrl, setBaseUrl] = useState(
    initialConn.baseUrl || (typeof window !== "undefined" ? window.location.origin : ""),
  );
  const [token, setToken] = useState(initialConn.token);
  const [remember, setRemember] = useState(Boolean(initialConn.remember));
  const [connectBaseInput, setConnectBaseInput] = useState(
    initialConn.baseUrl || (typeof window !== "undefined" ? window.location.origin : ""),
  );
  const [connectTokenInput, setConnectTokenInput] = useState("");
  const [connectError, setConnectError] = useState<string | null>(null);
  const [switchingHub, setSwitchingHub] = useState(false);

  const [tab, setTab] = useState<PrimaryTab>("inbox");
  const [cloudTab, setCloudTab] = useState<CloudSubTab>("goals");

  const [themePref, setThemePref] = useState<ThemePreference>(() => getThemePreference());
  const [systemScheme, setSystemScheme] = useState<"light" | "dark">(() =>
    typeof window !== "undefined" && window.matchMedia("(prefers-color-scheme: dark)").matches
      ? "dark"
      : "light",
  );
  const [renderedScheme, setRenderedScheme] = useState<"light" | "dark">(() => getRenderedScheme());

  const [announcement, setAnnouncement] = useState("");
  const announce = useCallback((msg: string) => {
    setAnnouncement("");
    requestAnimationFrame(() => setAnnouncement(msg));
  }, []);

  // Multi-Host Hub state
  const [sseState, setSseState] = useState<"live" | "reconnecting" | "offline">("offline");
  const [hubLoading, setHubLoading] = useState(false);
  const [nodes, setNodes] = useState<NodeRecord[]>([]);
  const [sessions, setSessions] = useState<RemoteSessionView[]>([]);
  const [decisions, setDecisions] = useState<DecisionCardView[]>([]);
  const [memories, setMemories] = useState<MemoryRecord[]>([]);
  const [lineageDocs, setLineageDocs] = useState<LineageDocRecord[]>([]);

  // Legacy Cloud agent state
  const [agentSession, setAgentSession] = useState<SessionSnapshot | null>(null);
  const [goals, setGoals] = useState<GoalSnapshot[]>([]);
  const [selectedGoalId, setSelectedGoalId] = useState<string | null>(null);
  const [conversation, setConversation] = useState<ConversationState | null>(null);
  const [artifacts, setArtifacts] = useState<PublishedArtifact[]>([]);
  const [models, setModels] = useState<ModelChoice[]>([]);
  const [selectedModel, setSelectedModel] = useState("");
  const [permissionTier, setPermissionTier] = useState<UiPermissionTier>("read_only");
  const [draft, setDraft] = useState("");
  const [cloudLoading, setCloudLoading] = useState(false);
  const [cloudError, setCloudError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [downloadingArtifactId, setDownloadingArtifactId] = useState<string | null>(null);

  const [rsiStanding, setRsiStanding] = useState<LoopStanding | null>(null);
  const [rsiHeld, setRsiHeld] = useState<HeldChange[]>([]);
  const [rsiCorrections, setRsiCorrections] = useState<CorrectionKind[]>([]);
  const [rsiChanges, setRsiChanges] = useState<LoopChange[]>([]);
  const [rsiSettings, setRsiSettings] = useState<LoopSettings | null>(null);

  const [schedules, setSchedules] = useState<Schedule[]>([]);
  const [webhooks, setWebhooks] = useState<WebhookTrigger[]>([]);
  const [hubVersion, setHubVersion] = useState<HubVersionResponse | null>(null);
  const [uiBootstrap, setUiBootstrap] = useState<UiBootstrapView | null>(null);
  const initialUiBuildId = useRef<string | null>(null);
  const [uiUpdateAvailable, setUiUpdateAvailable] = useState(false);
  const [cookieAuthenticated, setCookieAuthenticated] = useState(false);

  const hubRefreshTimer = useRef<number | null>(null);
  const stepUpAbortRef = useRef<AbortController | null>(null);

  const connected = (cookieAuthenticated || token.trim().length > 0) && !switchingHub;
  const performPasskeyStepUp = useCallback(
    async (actionScope: string): Promise<string> => {
      stepUpAbortRef.current?.abort();
      const abortController = new AbortController();
      stepUpAbortRef.current = abortController;
      const origin = (baseUrl || window.location.origin).replace(/\/+$/, "");
      const probe = new GesangClient({ baseUrl: origin, token: token.trim() || undefined });
      const { challengeId, options } = await probe.passkeyReauthOptions(actionScope);
      const pubKey = (options as { publicKey?: Record<string, unknown> }).publicKey ?? options;
      const rpId = typeof pubKey.rpId === "string" ? pubKey.rpId : undefined;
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
      const allowRaw = Array.isArray(pubKey.allowCredentials)
        ? (pubKey.allowCredentials as Array<{ id: string; type: PublicKeyCredentialType }>)
        : [];
      let cred: PublicKeyCredential | null = null;
      try {
        cred = (await navigator.credentials.get({
          signal: abortController.signal,
          publicKey: {
            challenge: toBuf(String(pubKey.challenge)),
            rpId,
            allowCredentials: allowRaw.map((c) => ({
              type: c.type,
              id: toBuf(c.id),
            })),
            userVerification: "preferred",
            timeout: 60_000,
          },
        })) as PublicKeyCredential | null;
        if (!cred) {
          throw new Error("Biometric verification was canceled.");
        }
        const assertion = cred.response as AuthenticatorAssertionResponse;
        const res = await probe.passkeyReauthVerify(challengeId, {
          id: cred.id,
          rawId: toB64u(cred.rawId),
          type: cred.type,
          response: {
            authenticatorData: toB64u(assertion.authenticatorData),
            clientDataJSON: toB64u(assertion.clientDataJSON),
            signature: toB64u(assertion.signature),
            userHandle: assertion.userHandle ? toB64u(assertion.userHandle) : null,
          },
        });
        return res.stepUpReceipt;
      } catch (err) {
        const status = (err as { status?: number })?.status;
        if (status === 404 && rpId && cred) {
          const pkStatic = window.PublicKeyCredential as unknown as {
            signalUnknownCredential?: (opts: { rpId: string; credentialId: string }) => Promise<void>;
          };
          if (pkStatic?.signalUnknownCredential) {
            void pkStatic
              .signalUnknownCredential({ rpId, credentialId: cred.id })
              .catch(() => undefined);
          }
        }
        throw err;
      } finally {
        if (stepUpAbortRef.current === abortController) {
          stepUpAbortRef.current = null;
        }
      }
    },
    [baseUrl, token],
  );

  const client = useMemo(
    () =>
      new GesangClient({
        baseUrl: (baseUrl || window.location.origin).replace(/\/+$/, ""),
        token: token.trim() || undefined,
        onStepUpRequired: performPasskeyStepUp,
      }),
    [baseUrl, token, performPasskeyStepUp],
  );

  // Probe existing HttpOnly cookie session on initial load
  useEffect(() => {
    void client
      .getAuthStatus()
      .then((status) => {
        if (status.authenticated) {
          setCookieAuthenticated(true);
        }
      })
      .catch(() => {
        // Older hub without /v1/auth/status
      });
  }, [client]);

  // Sync OS theme preference changes
  useEffect(() => {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const listener = (ev: MediaQueryListEvent) => {
      setSystemScheme(ev.matches ? "dark" : "light");
      setRenderedScheme(getRenderedScheme());
    };
    mq.addEventListener("change", listener);
    return () => mq.removeEventListener("change", listener);
  }, []);

  const handleChangeTheme = useCallback((pref: ThemePreference) => {
    applyThemePreference(pref);
    setThemePref(pref);
    setRenderedScheme(getRenderedScheme());
  }, []);

  const pendingCount = useMemo(
    () => decisions.filter((d) => d.status === "pending").length,
    [decisions],
  );
  const onlineCount = useMemo(
    () => nodes.filter((n) => n.status === "online").length,
    [nodes],
  );
  const driftedCount = useMemo(
    () => lineageDocs.filter((d) => d.drifted).length,
    [lineageDocs],
  );

  // Update document.title dynamically
  useEffect(() => {
    const label =
      tab === "inbox"
        ? "Inbox"
        : tab === "fleet"
          ? "Fleet"
          : tab === "memory"
            ? "Memory"
            : tab === "cloud"
              ? "Cloud"
              : "Settings";
    document.title = pendingCount > 0 ? `(${pendingCount}) ${label} | Gesang` : `${label} | Gesang`;
  }, [tab, pendingCount]);

  const refreshHub = useCallback(async () => {
    if (!connected) return;
    setHubLoading(true);
    try {
      const [nList, sList, dList, mList, lList] = await Promise.all([
        client.listNodes().catch(() => []),
        client.listRemoteSessions().catch(() => []),
        client.listDecisions().catch(() => []),
        client.listMemories().catch(() => []),
        client.listLineageDocs().catch(() => []),
      ]);
      setNodes(nList);
      setSessions(sList);
      setDecisions(dList);
      setMemories(mList);
      setLineageDocs(lList);
    } finally {
      setHubLoading(false);
    }
  }, [client, connected]);

  const scheduleHubRefresh = useCallback(() => {
    if (hubRefreshTimer.current !== null) return;
    hubRefreshTimer.current = window.setTimeout(() => {
      hubRefreshTimer.current = null;
      void refreshHub();
    }, 150);
  }, [refreshHub]);

  const checkVersion = useCallback(async () => {
    try {
      const ver = await client.getHubVersion();
      setHubVersion(ver);
      if (initialUiBuildId.current === null) {
        initialUiBuildId.current = ver.uiBuildId;
      } else if (
        ver.uiBuildId !== initialUiBuildId.current &&
        ver.uiBuildId !== "dev-unembedded"
      ) {
        setUiUpdateAvailable(true);
      }
    } catch {
      // Older hub without /v1/version degrades gracefully.
    }
    try {
      const boot = await client.getUiBootstrap();
      setUiBootstrap(boot);
    } catch {
      // Older hub without /v1/ui/bootstrap degrades gracefully.
    }
  }, [client]);

  // Global Hub SSE observer
  useEffect(() => {
    if (!connected) {
      setSseState("offline");
      return;
    }
    void refreshHub();
    void checkVersion();
    const ac = new AbortController();
    setSseState("reconnecting");

    void (async () => {
      try {
        for await (const ev of client.streamHubEvents({
          signal: ac.signal,
          reconnect: true,
          onOpen: () => {
            if (!ac.signal.aborted) {
              setSseState("live");
              void checkVersion();
            }
          },
          onReset: () => {
            void refreshHub();
          },
          onError: () => {
            if (!ac.signal.aborted) setSseState("reconnecting");
          },
        })) {
          if (ac.signal.aborted) break;
          setSseState("live");
          if (ev.kind === "decision.created") {
            announce("New decision awaiting your attention in Inbox.");
          } else if (ev.kind === "ui.config_updated") {
            void checkVersion();
          } else if (ev.kind === "ui.reload_available") {
            setUiUpdateAvailable(true);
          }
          scheduleHubRefresh();
        }
      } catch {
        if (!ac.signal.aborted) setSseState("offline");
      }
    })();

    return () => {
      ac.abort();
      if (hubRefreshTimer.current !== null) {
        window.clearTimeout(hubRefreshTimer.current);
        hubRefreshTimer.current = null;
      }
    };
  }, [client, connected, refreshHub, scheduleHubRefresh, announce]);

  // Load Cloud agent data lazily when visiting Cloud tab
  const refreshCloud = useCallback(async () => {
    if (!connected) return;
    setCloudLoading(true);
    setCloudError(null);
    try {
      const snap = await client.self();
      setAgentSession(snap);
      const agentId = snap.agent.id;
      const [page, modelChoices, standing, held, corrections, changes, settings, scheds, hooks] =
        await Promise.all([
          client.listGoals(agentId, { limit: 50 }).catch(() => ({ goals: [] })),
          client.models(agentId).catch(() => ({ models: [], current: null })),
          client.rsiStanding(agentId).catch(() => null),
          client.rsiHeld(agentId).catch(() => []),
          client.rsiCorrections(agentId).catch(() => []),
          client.rsiChanges(agentId).catch(() => []),
          client.rsiSettings(agentId).catch(() => null),
          client.listSchedules(agentId).catch(() => []),
          client.listWebhooks(agentId).catch(() => []),
        ]);
      setGoals(page.goals);
      setModels(modelChoices.models);
      if (modelChoices.current) {
        setSelectedModel(`${modelChoices.current.provider}/${modelChoices.current.modelId}`);
      }
      setRsiStanding(standing);
      setRsiHeld(held);
      setRsiCorrections(corrections);
      setRsiChanges(changes);
      setRsiSettings(settings);
      setSchedules(scheds);
      setWebhooks(hooks);
    } catch (err) {
      setCloudError(err instanceof Error ? err.message : "Failed to load cloud agent state.");
    } finally {
      setCloudLoading(false);
    }
  }, [client, connected]);

  useEffect(() => {
    if (connected && tab === "cloud" && !agentSession) {
      void refreshCloud();
    }
  }, [connected, tab, agentSession, refreshCloud]);

  const loadGoalDetail = useCallback(
    async (goalId: string) => {
      if (!agentSession) return;
      setCloudLoading(true);
      try {
        const [conv, arts] = await Promise.all([
          client.getConversation(agentSession.agent.id, goalId).catch(() => null),
          client
            .listArtifacts(agentSession.agent.id, goalId)
            .then((r) => r.artifacts)
            .catch(() => []),
        ]);
        setConversation(conv);
        setArtifacts(arts);
      } finally {
        setCloudLoading(false);
      }
    },
    [agentSession, client],
  );

  useEffect(() => {
    if (selectedGoalId && agentSession) {
      void loadGoalDetail(selectedGoalId);
    }
  }, [selectedGoalId, agentSession, loadGoalDetail]);

  async function handleConnect(e: React.FormEvent) {
    e.preventDefault();
    const cleanedUrl = (connectBaseInput.trim() || window.location.origin).replace(/\/+$/, "");
    const cleanedToken = connectTokenInput.trim();
    if (!cleanedToken) {
      setConnectError("Bearer token is required.");
      return;
    }
    setConnectError(null);
    const probe = new GesangClient({ baseUrl: cleanedUrl, token: cleanedToken });
    try {
      await probe.listNodes();
    } catch (err) {
      setConnectError(
        err instanceof Error
          ? `Could not verify token against ${cleanedUrl}: ${err.message}`
          : "Authentication failed.",
      );
      return;
    }
    saveConnection({ baseUrl: cleanedUrl, token: cleanedToken, remember });
    setBaseUrl(cleanedUrl);
    setToken(cleanedToken);
    setConnectTokenInput("");
    setSwitchingHub(false);
    setTab("inbox");
    announce("Connected to Gesang Hub.");
  }

  function handleSignOut() {
    void client.logoutSession().catch(() => {});
    clearConnection();
    setCookieAuthenticated(false);
    setToken("");
    setNodes([]);
    setSessions([]);
    setDecisions([]);
    setMemories([]);
    setLineageDocs([]);
    setAgentSession(null);
    setGoals([]);
    setSelectedGoalId(null);
    setConversation(null);
    setArtifacts([]);
    setSwitchingHub(false);
    setSseState("offline");
  }

  async function handleSubmitGoal() {
    if (!agentSession || !shouldPersistDraft(draft)) return;
    setSubmitting(true);
    setCloudError(null);
    try {
      const grant = agentSession.grant;
      if (!grant) {
        setCloudError("No active grant on this cloud agent.");
        return;
      }
      const selectedGoal = goals.find((g) => g.goalId === selectedGoalId) ?? null;
      await client.submitCommand(agentSession.agent.id, {
        authorization: { kind: "grant", id: grant.id, version: grant.version },
        command: selectedGoal
          ? {
              kind: "goal.input",
              goalId: selectedGoal.goalId,
              expectedVersion: selectedGoal.version,
              text: draft.trim(),
              grant: { id: grant.id, version: grant.version },
            }
          : {
              kind: "goal.submit",
              objective: draft.trim(),
              completionCriteria: [],
              grant: { id: grant.id, version: grant.version },
            },
      });
      setDraft("");
      await refreshCloud();
    } catch (err) {
      setCloudError(err instanceof Error ? err.message : "Failed to submit command.");
    } finally {
      setSubmitting(false);
    }
  }

  async function handleStopGoal() {
    if (!agentSession || !agentSession.grant || !selectedGoalId) return;
    const goal = goals.find((g) => g.goalId === selectedGoalId);
    if (!goal) return;
    setSubmitting(true);
    try {
      await client.submitCommand(agentSession.agent.id, {
        authorization: {
          kind: "grant",
          id: agentSession.grant.id,
          version: agentSession.grant.version,
        },
        command: {
          kind: "goal.stop",
          goalId: goal.goalId,
          expectedVersion: goal.version,
        },
      });
      await refreshCloud();
    } catch (err) {
      setCloudError(err instanceof Error ? err.message : "Failed to stop goal.");
    } finally {
      setSubmitting(false);
    }
  }

  async function handleDownloadArtifact(art: PublishedArtifact) {
    if (!agentSession) return;
    setDownloadingArtifactId(art.artifactId);
    try {
      const downloaded = await client.downloadArtifact(
        agentSession.agent.id,
        art.goalId,
        art.artifactId,
        { expectedSha256: art.sha256 },
      );
      const bytes = downloaded.bytes;
      const blob = new Blob(
        [bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer],
        {
          type: downloaded.contentType || "application/octet-stream",
        },
      );
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = downloaded.filename || art.name;
      a.click();
      URL.revokeObjectURL(url);
    } catch (err) {
      setCloudError(err instanceof Error ? err.message : "Artifact download failed.");
    } finally {
      setDownloadingArtifactId(null);
    }
  }

  const logoSrc =
    renderedScheme === "dark" ? "/gesang-flower-dark.svg" : "/gesang-flower-light.svg";

  if (!connected) {
    return (
      <SignInView
        logoSrc={logoSrc}
        defaultBaseUrl={connectBaseInput || window.location.origin}
        onAuthenticated={(origin, issuedToken) => {
          if (issuedToken) {
            saveConnection({ baseUrl: origin, token: issuedToken, remember: false });
            setToken(issuedToken);
          } else {
            clearConnection();
            setToken("");
            setCookieAuthenticated(true);
          }
          setBaseUrl(origin);
          setSwitchingHub(false);
          setTab("inbox");
        }}
        onAnnounce={announce}
      />
    );
  }

  const navContent = (
    <>
      <div className="sidebar-brand">
        <img src={logoSrc} alt="Gesang emblem" className="brand-mark" />
        <div>
          <div className="brand-title">gesang</div>
          <div className="brand-subtitle">Multi-host hub</div>
        </div>
      </div>

      <nav className="sidebar-nav" aria-label="Primary navigation">
        <button
          type="button"
          className={tab === "inbox" ? "nav-item active" : "nav-item"}
          aria-current={tab === "inbox" ? "page" : undefined}
          onClick={() => {
            setTab("inbox");
          }}
        >
          <span className="nav-item-lead">
            <svg className="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <polyline points="22 12 16 12 14 15 10 15 8 12 2 12" />
              <path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z" />
            </svg>
            <span className="nav-label">Inbox</span>
          </span>
          {pendingCount > 0 && <span className="nav-count">{pendingCount}</span>}
        </button>

        <button
          type="button"
          className={tab === "fleet" ? "nav-item active" : "nav-item"}
          aria-current={tab === "fleet" ? "page" : undefined}
          onClick={() => {
            setTab("fleet");
          }}
        >
          <span className="nav-item-lead">
            <svg className="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <rect x="2" y="3" width="20" height="8" rx="2" />
              <rect x="2" y="13" width="20" height="8" rx="2" />
              <line x1="6" y1="7" x2="6.01" y2="7" />
              <line x1="6" y1="17" x2="6.01" y2="17" />
            </svg>
            <span className="nav-label">Fleet</span>
          </span>
          <span className="nav-count">
            {onlineCount}/{nodes.length}
          </span>
        </button>

        <button
          type="button"
          className={tab === "memory" ? "nav-item active" : "nav-item"}
          aria-current={tab === "memory" ? "page" : undefined}
          onClick={() => {
            setTab("memory");
          }}
        >
          <span className="nav-item-lead">
            <svg className="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <path d="M4 19.5A2.5 2.5 0 0 1 6.5 17H20" />
              <path d="M6.5 2H20v20H6.5A2.5 2.5 0 0 1 4 19.5v-15A2.5 2.5 0 0 1 6.5 2z" />
            </svg>
            <span className="nav-label">Memory</span>
          </span>
          {driftedCount > 0 && <span className="status-dot warn" aria-label="Drifted lineage" />}
        </button>

        <button
          type="button"
          className={tab === "cloud" ? "nav-item active" : "nav-item"}
          aria-current={tab === "cloud" ? "page" : undefined}
          onClick={() => {
            setTab("cloud");
          }}
        >
          <span className="nav-item-lead">
            <svg className="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <path d="M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z" />
            </svg>
            <span className="nav-label">Cloud</span>
          </span>
        </button>

        <button
          type="button"
          className={tab === "settings" ? "nav-item active" : "nav-item"}
          aria-current={tab === "settings" ? "page" : undefined}
          onClick={() => {
            setTab("settings");
          }}
        >
          <span className="nav-item-lead">
            <svg className="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <circle cx="12" cy="12" r="3" />
              <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
            </svg>
            <span className="nav-label">Settings</span>
          </span>
        </button>
      </nav>

      <div className="sidebar-footer">
        <div className="sse-status">
          <span
            className={
              sseState === "live"
                ? "status-dot ok"
                : sseState === "reconnecting"
                  ? "status-dot warn"
                  : "status-dot err"
            }
          />
          <span>
            {sseState === "live"
              ? "Connected · Live"
              : sseState === "reconnecting"
                ? "Reconnecting..."
                : "Offline"}
          </span>
        </div>
        <div className="sidebar-host truncate mono">
          {baseUrl.replace(/^https?:\/\//i, "").replace(/\/+$/, "")}
        </div>
      </div>
    </>
  );

  const selectedGoal = goals.find((g) => g.goalId === selectedGoalId) ?? null;

  return (
    <div className="app-shell">
      <a href="#main-content" className="skip-link">
        Skip to content
      </a>

      <aside className="sidebar">{navContent}</aside>

      <div className="main-area">
        <header className="mobile-topbar">
          <div className="row-gap">
            <img src={logoSrc} alt="" className="brand-mark" />
            <span className="font-semibold">Gesang</span>
          </div>
          <span className="sse-status">
            <span
              className={
                sseState === "live"
                  ? "status-dot ok"
                  : sseState === "reconnecting"
                    ? "status-dot warn"
                    : "status-dot err"
              }
            />
            <span className="text-xs muted">
              {sseState === "live"
                ? "Live"
                : sseState === "reconnecting"
                  ? "Reconnecting"
                  : "Offline"}
            </span>
          </span>
        </header>

        {uiUpdateAvailable && (
          <div className="update-banner" role="status">
            <span>A newer web console build is live on this hub.</span>
            <button
              type="button"
              className="btn btn-primary btn-sm"
              onClick={() => window.location.reload()}
            >
              Reload now
            </button>
          </div>
        )}

        {uiBootstrap?.features.banner && (
          <div className="update-banner" role="status">
            <span>{uiBootstrap.features.banner.message}</span>
          </div>
        )}

        <main id="main-content" className="main-area app-main">
          {(() => {
            const matchingCards = (uiBootstrap?.opsCards ?? []).filter(
              (card) =>
                card.placement === "global" ||
                (tab === "inbox" && card.placement === "inbox_top") ||
                (tab === "fleet" && card.placement === "fleet_top") ||
                (tab === "settings" && card.placement === "settings_top"),
            );
            const sduiSlot: ReactNode =
              matchingCards.length > 0 ? (
                <div className="sdui-card-stack">
                  {matchingCards.map((card) => (
                    <SduiCard
                      key={card.id}
                      card={card}
                      onAction={async (
                        action: SduiActionButton,
                        formValues: Record<string, string>,
                      ) => {
                        const mergedBody =
                          action.method === "GET"
                            ? null
                            : { ...(action.body ?? {}), ...formValues };
                        await client.callDynamicAction(action.method, action.path, mergedBody);
                        await refreshHub();
                      }}
                    />
                  ))}
                </div>
              ) : null;

            return (
              <>
                {tab === "inbox" && (
                  <InboxView
                    client={client}
                    decisions={decisions}
                    loading={hubLoading}
                    onRefresh={refreshHub}
                    onAnnounce={announce}
                    sduiSlot={sduiSlot}
                  />
                )}

                {tab === "fleet" && (
                  <FleetView
                    client={client}
                    baseUrl={baseUrl}
                    nodes={nodes}
                    sessions={sessions}
                    onRefresh={refreshHub}
                    onAnnounce={announce}
                    sduiSlot={sduiSlot}
                  />
                )}
              </>
            );
          })()}

          {tab === "memory" && (
            <MemoryView
              client={client}
              memories={memories}
              lineageDocs={lineageDocs}
              loading={hubLoading}
              onRefresh={refreshHub}
              onAnnounce={announce}
            />
          )}

          {tab === "cloud" && (
            <div className="view-container flush">
              <div className="subtab-bar" role="tablist" aria-label="Cloud sections">
                <button
                  type="button"
                  role="tab"
                  aria-selected={cloudTab === "goals"}
                  className={cloudTab === "goals" ? "subtab active" : "subtab"}
                  onClick={() => setCloudTab("goals")}
                >
                  Goals
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={cloudTab === "automation"}
                  className={cloudTab === "automation" ? "subtab active" : "subtab"}
                  onClick={() => setCloudTab("automation")}
                >
                  Automation
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={cloudTab === "rsi"}
                  className={cloudTab === "rsi" ? "subtab active" : "subtab"}
                  onClick={() => setCloudTab("rsi")}
                >
                  Cloud RSI
                </button>
              </div>

              {cloudTab === "goals" && (
                <WorkspaceView
                  connected={connected}
                  selectedGoal={selectedGoal}
                  conversation={conversation}
                  artifacts={artifacts}
                  models={models}
                  selectedModel={selectedModel}
                  permissionTier={permissionTier}
                  draftText={draft}
                  submitting={submitting}
                  loadingDetail={cloudLoading}
                  detailError={cloudError}
                  sseStatus={sseState === "live" ? "connected" : sseState === "reconnecting" ? "reconnecting" : "idle"}
                  downloadingArtifactId={downloadingArtifactId}
                  onDraftChange={setDraft}
                  onChangeModel={setSelectedModel}
                  onChangePermissionTier={setPermissionTier}
                  onSubmitDraft={() => void handleSubmitGoal()}
                  onStopGoal={() => void handleStopGoal()}
                  onRetryDetail={() => void refreshCloud()}
                  onDownloadArtifact={(art) => void handleDownloadArtifact(art)}
                />
              )}

              {cloudTab === "automation" && (
                <SchedulesWebhooksView
                  schedules={schedules}
                  webhooks={webhooks}
                  loading={cloudLoading}
                  error={cloudError}
                  onRefresh={() => void refreshCloud()}
                  onCreateSchedule={async (def: Omit<ScheduleDefinition, "authorization">) => {
                    if (!agentSession) return;
                    const authorization = agentSession.grant
                      ? {
                          kind: "grant" as const,
                          id: agentSession.grant.id,
                          version: agentSession.grant.version,
                        }
                      : { kind: "owner" as const };
                    await client.createSchedule(agentSession.agent.id, {
                      ...def,
                      authorization,
                    });
                    await refreshCloud();
                  }}
                  onDeleteSchedule={async (id: string) => {
                    if (!agentSession) return;
                    await client.deleteSchedule(agentSession.agent.id, id);
                    await refreshCloud();
                  }}
                  onCreateWebhook={async (def: Omit<WebhookTriggerDefinition, "authorization">) => {
                    if (!agentSession) return;
                    const authorization = agentSession.grant
                      ? {
                          kind: "grant" as const,
                          id: agentSession.grant.id,
                          version: agentSession.grant.version,
                        }
                      : { kind: "owner" as const };
                    await client.createWebhook(agentSession.agent.id, {
                      ...def,
                      authorization,
                    });
                    await refreshCloud();
                  }}
                  onDeleteWebhook={async (id: string) => {
                    if (!agentSession) return;
                    await client.deleteWebhook(agentSession.agent.id, id);
                    await refreshCloud();
                  }}
                />
              )}

              {cloudTab === "rsi" && (
                <RsiView
                  standing={rsiStanding}
                  held={rsiHeld}
                  corrections={rsiCorrections}
                  changes={rsiChanges}
                  settings={rsiSettings}
                  loading={cloudLoading}
                  error={cloudError}
                  onRefresh={() => void refreshCloud()}
                  onDecideHeld={async (id: string, approve: boolean) => {
                    if (!agentSession) return;
                    await client.rsiDecideHeld(agentSession.agent.id, id, approve);
                    await refreshCloud();
                  }}
                  onUndoChange={async (id: string) => {
                    if (!agentSession) return;
                    await client.rsiUndo(agentSession.agent.id, id);
                    await refreshCloud();
                  }}
                  onAnswerCorrection={async (key: string, learn: boolean) => {
                    if (!agentSession) return;
                    await client.rsiAnswerCorrection(agentSession.agent.id, key, learn);
                    await refreshCloud();
                  }}
                  onUpdateSettings={async (patch: LoopSettingsPatch) => {
                    if (!agentSession) return;
                    await client.updateRsiSettings(agentSession.agent.id, patch);
                    await refreshCloud();
                  }}
                />
              )}
            </div>
          )}

          {tab === "settings" && (
            <SettingsView
              client={client}
              baseUrl={baseUrl}
              sseState={sseState}
              nodes={nodes}
              hubVersion={hubVersion}
              themePref={themePref}
              systemScheme={systemScheme}
              onChangeTheme={handleChangeTheme}
              onRefresh={refreshHub}
              sduiSlot={
                (() => {
                  const settingsCards = (uiBootstrap?.opsCards ?? []).filter(
                    (card) => card.placement === "global" || card.placement === "settings_top",
                  );
                  if (settingsCards.length === 0) return null;
                  return (
                    <div className="sdui-card-stack">
                      {settingsCards.map((card) => (
                        <SduiCard
                          key={card.id}
                          card={card}
                          onAction={async (
                            action: SduiActionButton,
                            formValues: Record<string, string>,
                          ) => {
                            const mergedBody =
                              action.method === "GET"
                                ? null
                                : { ...(action.body ?? {}), ...formValues };
                            await client.callDynamicAction(action.method, action.path, mergedBody);
                            await refreshHub();
                          }}
                        />
                      ))}
                    </div>
                  );
                })()
              }
              onSwitchHub={() => {
                setConnectBaseInput(baseUrl);
                setConnectError(null);
                setSwitchingHub(true);
              }}
              onSignOut={handleSignOut}
              onAnnounce={announce}
            />
          )}
        </main>
      </div>

      <div className="visually-hidden" aria-live="polite">
        {announcement}
      </div>

      <nav className="mobile-bottom-nav" aria-label="Primary navigation">
        <button
          type="button"
          className={tab === "inbox" ? "bottom-nav-item active" : "bottom-nav-item"}
          aria-current={tab === "inbox" ? "page" : undefined}
          onClick={() => setTab("inbox")}
        >
          <svg viewBox="0 0 24 24" className="bottom-nav-icon" aria-hidden="true">
            <path d="M4 5h16v11h-4l-2 3h-4l-2-3H4z" />
          </svg>
          <span>Inbox</span>
          {pendingCount > 0 && <span className="bottom-nav-badge">{pendingCount}</span>}
        </button>
        <button
          type="button"
          className={tab === "fleet" ? "bottom-nav-item active" : "bottom-nav-item"}
          aria-current={tab === "fleet" ? "page" : undefined}
          onClick={() => setTab("fleet")}
        >
          <svg viewBox="0 0 24 24" className="bottom-nav-icon" aria-hidden="true">
            <rect x="4" y="4" width="16" height="6" rx="1.5" />
            <rect x="4" y="14" width="16" height="6" rx="1.5" />
          </svg>
          <span>Fleet</span>
        </button>
        <button
          type="button"
          className={tab === "memory" ? "bottom-nav-item active" : "bottom-nav-item"}
          aria-current={tab === "memory" ? "page" : undefined}
          onClick={() => setTab("memory")}
        >
          <svg viewBox="0 0 24 24" className="bottom-nav-icon" aria-hidden="true">
            <path d="M6 4h11a1 1 0 0 1 1 1v15H7a2 2 0 0 1-2-2V5a1 1 0 0 1 1-1z" />
            <path d="M9 9h6M9 13h4" />
          </svg>
          <span>Memory</span>
        </button>
        <button
          type="button"
          className={tab === "cloud" ? "bottom-nav-item active" : "bottom-nav-item"}
          aria-current={tab === "cloud" ? "page" : undefined}
          onClick={() => setTab("cloud")}
        >
          <svg viewBox="0 0 24 24" className="bottom-nav-icon" aria-hidden="true">
            <path d="M7 18h10a4 4 0 0 0 .8-7.9A5.5 5.5 0 0 0 7.2 8.7 3.8 3.8 0 0 0 7 18z" />
          </svg>
          <span>Cloud</span>
        </button>
        <button
          type="button"
          className={tab === "settings" ? "bottom-nav-item active" : "bottom-nav-item"}
          aria-current={tab === "settings" ? "page" : undefined}
          onClick={() => setTab("settings")}
        >
          <svg viewBox="0 0 24 24" className="bottom-nav-icon" aria-hidden="true">
            <circle cx="12" cy="12" r="3" />
            <path d="M12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M18.4 5.6l-2.1 2.1M7.7 16.3l-2.1 2.1" />
          </svg>
          <span>Settings</span>
        </button>
      </nav>
    </div>
  );
}
export default App;
