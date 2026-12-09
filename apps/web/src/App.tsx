import { useCallback, useEffect, useMemo, useState } from "react";
import {
  GesangApiError,
  GesangClient,
  type AgentEvent,
  type ConversationState,
  type CorrectionKind,
  type GoalSnapshot,
  type Grant,
  type HeldChange,
  type LoopChange,
  type LoopSettings,
  type LoopSettingsPatch,
  type LoopStanding,
  type ModelChoice,
  type PublishedArtifact,
  type Schedule,
  type ScheduleDefinition,
  type SessionSnapshot,
  type WebhookTrigger,
  type WebhookTriggerDefinition,
} from "@gesang/sdk";
import { MobileDrawer } from "./components/MobileDrawer";
import { RsiView } from "./components/RsiView";
import { SchedulesWebhooksView } from "./components/SchedulesWebhooksView";
import { WorkspaceView, formatGoalStatus, statusTone } from "./components/WorkspaceView";
import {
  applyThemePreference,
  clearConnection,
  getThemePreference,
  loadCachedGoals,
  loadConnection,
  modeToPermissionTier,
  permissionTierToMode,
  saveCachedGoals,
  saveConnection,
  shouldPersistDraft,
  type ThemePreference,
  type UiPermissionTier,
} from "./state/storage";

type ActiveTab = "workspace" | "automation" | "rsi";

export function App() {
  const initialConn = useMemo(() => {
    const params = new URLSearchParams(window.location.search);
    const saved = loadConnection();
    return {
      baseUrl: params.get("baseUrl") ?? saved.baseUrl,
      token: params.get("token") ?? saved.token,
    };
  }, []);

  const [baseUrlInput, setBaseUrlInput] = useState(initialConn.baseUrl);
  const [tokenInput, setTokenInput] = useState(initialConn.token);
  const [connection, setConnection] = useState(initialConn);
  const [connectOpen, setConnectOpen] = useState(!initialConn.token);

  const [activeTab, setActiveTab] = useState<ActiveTab>("workspace");
  const [drawerOpen, setDrawerOpen] = useState(false);

  const [themePref, setThemePref] = useState<ThemePreference>(() => getThemePreference());

  const [session, setSession] = useState<SessionSnapshot | null>(null);
  const [activeGrant, setActiveGrant] = useState<Grant | null>(null);
  const [permissionTier, setPermissionTier] = useState<UiPermissionTier>("read_only");
  const [models, setModels] = useState<ModelChoice[]>([]);
  const [selectedModel, setSelectedModel] = useState("");

  // Instant-open history from localStorage; never holds empty drafts
  const [goals, setGoals] = useState<GoalSnapshot[]>(() => loadCachedGoals());
  const [selectedGoalId, setSelectedGoalId] = useState<string | null>(null);
  const [draftText, setDraftText] = useState("");
  const [submitting, setSubmitting] = useState(false);

  const [conversation, setConversation] = useState<ConversationState | null>(null);
  const [artifacts, setArtifacts] = useState<PublishedArtifact[]>([]);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [downloadingArtifactId, setDownloadingArtifactId] = useState<string | null>(null);
  const [sseStatus, setSseStatus] = useState<"idle" | "connected" | "reconnecting" | "error">("idle");

  const [schedules, setSchedules] = useState<Schedule[]>([]);
  const [webhooks, setWebhooks] = useState<WebhookTrigger[]>([]);
  const [automationLoading, setAutomationLoading] = useState(false);
  const [automationError, setAutomationError] = useState<string | null>(null);

  const [rsiStanding, setRsiStanding] = useState<LoopStanding | null>(null);
  const [rsiChanges, setRsiChanges] = useState<LoopChange[]>([]);
  const [rsiHeld, setRsiHeld] = useState<HeldChange[]>([]);
  const [rsiCorrections, setRsiCorrections] = useState<CorrectionKind[]>([]);
  const [rsiSettings, setRsiSettings] = useState<LoopSettings | null>(null);
  const [rsiLoading, setRsiLoading] = useState(false);
  const [rsiError, setRsiError] = useState<string | null>(null);

  const [globalError, setGlobalError] = useState<string | null>(null);

  const client = useMemo(() => {
    if (!connection.token) return null;
    return new GesangClient({
      baseUrl: connection.baseUrl.trim() || window.location.origin,
      token: connection.token.trim(),
    });
  }, [connection]);

  const agentId = session?.agent.id ?? null;

  const selectedGoal = useMemo(
    () => goals.find((g) => g.goalId === selectedGoalId) ?? null,
    [goals, selectedGoalId],
  );

  // Sync system color-scheme changes & cross-tab localStorage overrides
  useEffect(() => {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const update = () => {
      setThemePref(getThemePreference());
    };
    mq.addEventListener("change", update);
    window.addEventListener("storage", update);
    return () => {
      mq.removeEventListener("change", update);
      window.removeEventListener("storage", update);
    };
  }, []);

  const handleSelectTheme = (pref: ThemePreference) => {
    applyThemePreference(pref);
    setThemePref(pref);
  };

  // Bootstrap session, goals, and models
  useEffect(() => {
    if (!client) {
      setSession(null);
      return;
    }
    const ac = new AbortController();
    setGlobalError(null);

    void (async () => {
      try {
        const snap = await client.self(ac.signal);
        if (ac.signal.aborted) return;
        setSession(snap);
        setActiveGrant(snap.grant);
        setPermissionTier(modeToPermissionTier(snap.grant?.mode));

        const [goalPage, modelCatalog] = await Promise.all([
          client.listGoals(snap.agent.id, { limit: 30 }, ac.signal),
          client.models(snap.agent.id, ac.signal).catch(() => null),
        ]);
        if (ac.signal.aborted) return;
        setGoals(goalPage.goals);
        saveCachedGoals(goalPage.goals);

        if (modelCatalog) {
          setModels(modelCatalog.models);
          if (modelCatalog.current) {
            setSelectedModel(`${modelCatalog.current.provider}/${modelCatalog.current.modelId}`);
          } else if (modelCatalog.models[0]) {
            setSelectedModel(`${modelCatalog.models[0].provider}/${modelCatalog.models[0].modelId}`);
          }
        }
      } catch (err) {
        if (ac.signal.aborted) return;
        setGlobalError(err instanceof Error ? err.message : "Failed to connect to gateway");
      }
    })();

    return () => ac.abort();
  }, [client]);

  const loadGoalDetail = useCallback(
    async (gId: string, signal?: AbortSignal) => {
      if (!client || !agentId) return;
      setLoadingDetail(true);
      setDetailError(null);
      try {
        const [goalSnap, convSnap, artResp] = await Promise.all([
          client.getGoal(agentId, gId, signal),
          client.getConversation(agentId, gId, signal),
          client.listArtifacts(agentId, gId, signal),
        ]);
        if (signal?.aborted) return;
        setGoals((prev) => {
          const updated = prev.some((g) => g.goalId === goalSnap.goalId)
            ? prev.map((g) => (g.goalId === goalSnap.goalId ? goalSnap : g))
            : [goalSnap, ...prev];
          saveCachedGoals(updated);
          return updated;
        });
        setConversation(convSnap);
        setArtifacts(artResp.artifacts);
      } catch (err) {
        if (signal?.aborted) return;
        setDetailError(err instanceof Error ? err.message : "Failed to load goal details");
      } finally {
        if (!signal?.aborted) setLoadingDetail(false);
      }
    },
    [client, agentId],
  );

  // Load selected goal & subscribe to SSE with Last-Event-ID resumption
  useEffect(() => {
    if (!client || !agentId || !selectedGoalId) {
      setConversation(null);
      setArtifacts([]);
      setSseStatus("idle");
      return;
    }

    const ac = new AbortController();
    void loadGoalDetail(selectedGoalId, ac.signal);

    setSseStatus("connected");
    void (async () => {
      try {
        for await (const event of client.streamEvents(agentId, {
          goalId: selectedGoalId,
          signal: ac.signal,
          reconnect: true,
          reconnectDelayMs: 1200,
          onResyncRequired: async (_ev: AgentEvent) => {
            await loadGoalDetail(selectedGoalId, ac.signal);
          },
          onError: () => {
            if (!ac.signal.aborted) setSseStatus("reconnecting");
          },
        })) {
          if (ac.signal.aborted) break;
          setSseStatus("connected");
          if (event.kind === "snapshot" && event.state && typeof event.state === "object") {
            const st = event.state as Partial<GoalSnapshot>;
            if (st.goalId) {
              setGoals((prev) => {
                const next = prev.map((g) => (g.goalId === st.goalId ? { ...g, ...st } : g));
                saveCachedGoals(next);
                return next;
              });
            }
          } else if (event.kind === "update") {
            void loadGoalDetail(selectedGoalId, ac.signal);
          }
        }
      } catch (err) {
        if (!ac.signal.aborted) {
          setSseStatus("error");
          setDetailError(err instanceof Error ? err.message : "Event stream disconnected");
        }
      }
    })();

    return () => ac.abort();
  }, [client, agentId, selectedGoalId, loadGoalDetail]);

  const loadAutomation = useCallback(async () => {
    if (!client || !agentId) return;
    setAutomationLoading(true);
    setAutomationError(null);
    try {
      const [s, w] = await Promise.all([
        client.listSchedules(agentId),
        client.listWebhooks(agentId),
      ]);
      setSchedules(s);
      setWebhooks(w);
    } catch (err) {
      setAutomationError(err instanceof Error ? err.message : "Failed to load schedules & webhooks");
    } finally {
      setAutomationLoading(false);
    }
  }, [client, agentId]);

  const loadRsi = useCallback(async () => {
    if (!client || !agentId) return;
    setRsiLoading(true);
    setRsiError(null);
    try {
      const [standing, changes, held, corrections, settings] = await Promise.all([
        client.rsiStanding(agentId),
        client.rsiChanges(agentId),
        client.rsiHeld(agentId),
        client.rsiCorrections(agentId),
        client.rsiSettings(agentId),
      ]);
      setRsiStanding(standing);
      setRsiChanges(changes);
      setRsiHeld(held);
      setRsiCorrections(corrections);
      setRsiSettings(settings);
    } catch (err) {
      setRsiError(err instanceof Error ? err.message : "Failed to load RSI state");
    } finally {
      setRsiLoading(false);
    }
  }, [client, agentId]);

  useEffect(() => {
    if (!client || !agentId) return;
    if (activeTab === "automation") void loadAutomation();
    if (activeTab === "rsi") void loadRsi();
  }, [activeTab, client, agentId, loadAutomation, loadRsi]);

  const ensureActiveGrant = async (): Promise<Grant> => {
    if (!client || !agentId) throw new Error("Not connected");
    const desiredMode = permissionTierToMode(permissionTier);
    if (activeGrant && !activeGrant.revokedAt && activeGrant.mode === desiredMode) {
      return activeGrant;
    }
    const granted = await client.putGrant(agentId, { mode: desiredMode, scopes: [] });
    setActiveGrant(granted);
    return granted;
  };

  const handleChangePermissionTier = async (tier: UiPermissionTier) => {
    setPermissionTier(tier);
    if (!client || !agentId) return;
    try {
      const granted = await client.putGrant(agentId, {
        mode: permissionTierToMode(tier),
        scopes: [],
      });
      setActiveGrant(granted);
    } catch (err) {
      setGlobalError(err instanceof Error ? err.message : "Failed to update permission");
    }
  };

  const handleSubmitDraft = async () => {
    if (!client || !agentId || !shouldPersistDraft(draftText)) return;
    setSubmitting(true);
    setDetailError(null);
    try {
      const text = draftText.trim();
      const grant = await ensureActiveGrant();
      if (!selectedGoal) {
        const receipt = await client.submitCommand(agentId, {
          authorization: { kind: "grant", id: grant.id, version: grant.version },
          command: {
            kind: "goal.submit",
            objective: text,
            completionCriteria: [],
            grant: { id: grant.id, version: grant.version },
          },
        });
        setDraftText("");
        const eng = receipt.engineReceipt as { goalId?: string } | null;
        if (eng?.goalId) {
          setSelectedGoalId(eng.goalId);
          await loadGoalDetail(eng.goalId);
        } else {
          const page = await client.listGoals(agentId, { limit: 30 });
          setGoals(page.goals);
          saveCachedGoals(page.goals);
          if (page.goals[0]) setSelectedGoalId(page.goals[0].goalId);
        }
      } else {
        await client.submitCommand(agentId, {
          authorization: { kind: "owner" },
          command: {
            kind: "goal.input",
            goalId: selectedGoal.goalId,
            expectedVersion: selectedGoal.version,
            text,
            questionId: selectedGoal.waiting?.questionId,
          },
        });
        setDraftText("");
        await loadGoalDetail(selectedGoal.goalId);
      }
    } catch (err) {
      setDetailError(
        err instanceof GesangApiError ? `${err.code}: ${err.message}` : "Failed to submit command",
      );
    } finally {
      setSubmitting(false);
    }
  };

  const handleStopGoal = async () => {
    if (!client || !agentId || !selectedGoal) return;
    setSubmitting(true);
    try {
      await client.submitCommand(agentId, {
        authorization: { kind: "owner" },
        command: {
          kind: "goal.stop",
          goalId: selectedGoal.goalId,
          expectedVersion: selectedGoal.version,
        },
      });
      await loadGoalDetail(selectedGoal.goalId);
    } catch (err) {
      setDetailError(err instanceof Error ? err.message : "Failed to stop goal");
    } finally {
      setSubmitting(false);
    }
  };

  const handleDownloadArtifact = async (art: PublishedArtifact) => {
    if (!client || !agentId || !selectedGoal) return;
    setDownloadingArtifactId(art.artifactId);
    try {
      const downloaded = await client.downloadArtifact(agentId, selectedGoal.goalId, art.artifactId, {
        expectedSha256: art.sha256,
      });
      const blob = new Blob([new Uint8Array(downloaded.bytes)], {
        type: downloaded.contentType ?? "application/octet-stream",
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = downloaded.filename ?? art.name;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    } catch (err) {
      setDetailError(err instanceof Error ? err.message : "Artifact download failed");
    } finally {
      setDownloadingArtifactId(null);
    }
  };

  const sidebarContent = (
    <>
      <div className="sidebar-header">
        <div className="brand">
          <img
            src="/gesang-flower-light.svg"
            alt=""
            width={22}
            height={22}
            className="brand-logo-light"
          />
          <img
            src="/gesang-flower-dark.svg"
            alt=""
            width={22}
            height={22}
            className="brand-logo-dark"
          />
          <span>Gesang</span>
        </div>
        <button
          type="button"
          className="btn btn-sm"
          onClick={() => {
            setSelectedGoalId(null);
            setDraftText("");
            setActiveTab("workspace");
            setDrawerOpen(false);
          }}
        >
          New goal
        </button>
      </div>

      <nav className="nav-tabs" aria-label="Primary views">
        <button
          type="button"
          className="nav-tab"
          aria-current={activeTab === "workspace" ? "page" : undefined}
          onClick={() => {
            setActiveTab("workspace");
            setDrawerOpen(false);
          }}
        >
          <span>Workspace</span>
        </button>
        <button
          type="button"
          className="nav-tab"
          aria-current={activeTab === "automation" ? "page" : undefined}
          onClick={() => {
            setActiveTab("automation");
            setDrawerOpen(false);
          }}
        >
          <span>Schedules &amp; Webhooks</span>
        </button>
        <button
          type="button"
          className="nav-tab"
          aria-current={activeTab === "rsi" ? "page" : undefined}
          onClick={() => {
            setActiveTab("rsi");
            setDrawerOpen(false);
          }}
        >
          <span>RSI</span>
          {rsiHeld.length > 0 && <span className="muted num">{rsiHeld.length}</span>}
        </button>
      </nav>

      <div className="sidebar-section-header">
        <span>History</span>
        <span className="num">{goals.length}</span>
      </div>

      <div className="history-list" role="listbox" aria-label="Goal history">
        {goals.length === 0 ? (
          <div className="muted" style={{ padding: "12px 10px", fontSize: "12px" }}>
            No goals yet.
          </div>
        ) : (
          goals.map((g) => (
            <button
              key={g.goalId}
              type="button"
              role="option"
              aria-selected={selectedGoalId === g.goalId && activeTab === "workspace"}
              className="history-item"
              onClick={() => {
                setSelectedGoalId(g.goalId);
                setActiveTab("workspace");
                setDrawerOpen(false);
              }}
            >
              <span className="history-item-title">{g.objective}</span>
              <span className="history-item-meta">
                <span className="status-dot-wrap">
                  <span className="status-dot" data-tone={statusTone(g.status)} />
                  {formatGoalStatus(g.status)}
                </span>
                <span className="mono">{g.goalId.slice(0, 8)}</span>
              </span>
            </button>
          ))
        )}
      </div>

      <div className="sidebar-footer">
        <div className="footer-row">
          <span className="status-dot-wrap">
            <span className="status-dot" data-tone={session ? "ok" : "warn"} />
            {session ? `Agent ${session.agent.id.slice(0, 8)}` : "Disconnected"}
          </span>
          <button
            type="button"
            className="btn btn-ghost btn-sm"
            onClick={() => setConnectOpen((v) => !v)}
          >
            {session ? "Settings" : "Connect"}
          </button>
        </div>
      </div>
    </>
  );

  return (
    <div className="app-shell">
      <aside className="sidebar sidebar-desktop" aria-label="Sidebar">
        {sidebarContent}
      </aside>

      <MobileDrawer open={drawerOpen} onClose={() => setDrawerOpen(false)}>
        {sidebarContent}
      </MobileDrawer>

      <main className="main-pane">
        <header className="topbar">
          <div className="topbar-left">
            <button
              type="button"
              className="btn btn-sm mobile-menu-btn"
              aria-label="Open navigation menu"
              aria-expanded={drawerOpen}
              aria-controls="mobile-nav-drawer"
              onClick={() => setDrawerOpen(true)}
            >
              Menu
            </button>
            <h1 className="topbar-title">
              {activeTab === "workspace"
                ? selectedGoal?.objective ?? "New goal"
                : activeTab === "automation"
                  ? "Schedules & Webhooks"
                  : "Recursive self-improvement"}
            </h1>
          </div>
          <div className="topbar-right">
            <div className="segmented" role="group" aria-label="Color scheme">
              {(["system", "light", "dark"] as const).map((mode) => (
                <button
                  key={mode}
                  type="button"
                  aria-pressed={themePref === mode}
                  onClick={() => handleSelectTheme(mode)}
                >
                  {mode[0]!.toUpperCase() + mode.slice(1)}
                </button>
              ))}
            </div>
          </div>
        </header>

        {globalError && (
          <div style={{ padding: "12px 24px 0" }}>
            <div className="inline-error" role="alert">
              <span>{globalError}</span>
              <button type="button" className="btn btn-sm" onClick={() => setGlobalError(null)}>
                Dismiss
              </button>
            </div>
          </div>
        )}

        {connectOpen && (
          <section style={{ padding: "16px 24px 0" }} aria-label="Gateway connection">
            <form
              className="panel form-grid"
              onSubmit={(e) => {
                e.preventDefault();
                const next = { baseUrl: baseUrlInput.trim(), token: tokenInput.trim() };
                saveConnection(next);
                setConnection(next);
                setConnectOpen(false);
              }}
            >
              <div className="field">
                <label htmlFor="conn-url">Gateway URL (blank = current origin)</label>
                <input
                  id="conn-url"
                  className="input mono"
                  placeholder="http://127.0.0.1:8080"
                  value={baseUrlInput}
                  onChange={(e) => setBaseUrlInput(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="conn-token">Bearer token</label>
                <input
                  id="conn-token"
                  type="password"
                  className="input mono"
                  placeholder="Enter owner token"
                  value={tokenInput}
                  onChange={(e) => setTokenInput(e.target.value)}
                  required
                />
              </div>
              <div style={{ display: "flex", gap: "8px" }}>
                <button type="submit" className="btn btn-primary">
                  Connect
                </button>
                {connection.token && (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      clearConnection();
                      setConnection({ baseUrl: "", token: "" });
                      setTokenInput("");
                    }}
                  >
                    Disconnect
                  </button>
                )}
              </div>
            </form>
          </section>
        )}

        {activeTab === "workspace" && (
          <WorkspaceView
            selectedGoal={selectedGoal}
            conversation={conversation}
            artifacts={artifacts}
            loadingDetail={loadingDetail}
            detailError={detailError}
            onRetryDetail={() => selectedGoalId && void loadGoalDetail(selectedGoalId)}
            draftText={draftText}
            onDraftChange={setDraftText}
            onSubmitDraft={() => void handleSubmitDraft()}
            submitting={submitting}
            onStopGoal={() => void handleStopGoal()}
            permissionTier={permissionTier}
            onChangePermissionTier={(tier) => void handleChangePermissionTier(tier)}
            models={models}
            selectedModel={selectedModel}
            onChangeModel={setSelectedModel}
            onDownloadArtifact={(art) => void handleDownloadArtifact(art)}
            downloadingArtifactId={downloadingArtifactId}
            sseStatus={sseStatus}
            connected={Boolean(client && agentId)}
          />
        )}

        {activeTab === "automation" && (
          <SchedulesWebhooksView
            schedules={schedules}
            webhooks={webhooks}
            loading={automationLoading}
            error={automationError}
            onRefresh={() => void loadAutomation()}
            onCreateSchedule={async (def: Omit<ScheduleDefinition, "authorization">) => {
              if (!client || !agentId) return;
              const grant = await ensureActiveGrant();
              const rawPayload = def.payload as { objective?: string };
              await client.createSchedule(agentId, {
                ...def,
                payload: {
                  kind: "goal.submit",
                  objective: rawPayload.objective ?? "",
                  completionCriteria: [],
                  grant: { id: grant.id, version: grant.version },
                },
                authorization: { kind: "grant", id: grant.id, version: grant.version },
              });
              await loadAutomation();
            }}
            onDeleteSchedule={async (id) => {
              if (!client || !agentId) return;
              await client.deleteSchedule(agentId, id);
              await loadAutomation();
            }}
            onCreateWebhook={async (def: Omit<WebhookTriggerDefinition, "authorization">) => {
              if (!client || !agentId) return;
              const grant = await ensureActiveGrant();
              const rawPayload = def.payload as { objective?: string };
              await client.createWebhook(agentId, {
                ...def,
                payload: {
                  kind: "goal.submit",
                  objective: rawPayload.objective ?? "",
                  completionCriteria: [],
                  grant: { id: grant.id, version: grant.version },
                },
                authorization: { kind: "grant", id: grant.id, version: grant.version },
              });
              await loadAutomation();
            }}
            onDeleteWebhook={async (id) => {
              if (!client || !agentId) return;
              await client.deleteWebhook(agentId, id);
              await loadAutomation();
            }}
          />
        )}

        {activeTab === "rsi" && (
          <RsiView
            standing={rsiStanding}
            changes={rsiChanges}
            held={rsiHeld}
            corrections={rsiCorrections}
            settings={rsiSettings}
            loading={rsiLoading}
            error={rsiError}
            onRefresh={() => void loadRsi()}
            onUndoChange={async (id) => {
              if (!client || !agentId) return;
              await client.rsiUndo(agentId, id);
              await loadRsi();
            }}
            onDecideHeld={async (id, approve) => {
              if (!client || !agentId) return;
              await client.rsiDecideHeld(agentId, id, approve);
              await loadRsi();
            }}
            onAnswerCorrection={async (key, learn) => {
              if (!client || !agentId) return;
              await client.rsiAnswerCorrection(agentId, key, learn);
              await loadRsi();
            }}
            onUpdateSettings={async (patch: LoopSettingsPatch) => {
              if (!client || !agentId) return;
              const updated = await client.updateRsiSettings(agentId, patch);
              setRsiSettings(updated);
              await loadRsi();
            }}
          />
        )}
      </main>
    </div>
  );
}
