import type { PermissionMode } from "@gesang/sdk";

export type ThemePreference = "system" | "light" | "dark";

export interface ConnectionConfig {
  baseUrl: string;
  token: string;
  remember?: boolean;
}

const LEGACY_GOALS_CACHE_KEY = "gesang.goals.cache.v1";
const CONNECTION_KEY = "gesang.connection.v1";
const COLOR_SCHEME_KEY = "color-scheme";

function purgeLegacyCache(): void {
  try {
    localStorage.removeItem(LEGACY_GOALS_CACHE_KEY);
  } catch {
    // Ignore storage errors
  }
}

export function loadConnection(): ConnectionConfig {
  purgeLegacyCache();
  try {
    const sessionRaw = sessionStorage.getItem(CONNECTION_KEY);
    if (sessionRaw) {
      const parsed = JSON.parse(sessionRaw) as Partial<ConnectionConfig>;
      return {
        baseUrl: typeof parsed.baseUrl === "string" ? parsed.baseUrl : "",
        token: typeof parsed.token === "string" ? parsed.token : "",
        remember: false,
      };
    }
    const localRaw = localStorage.getItem(CONNECTION_KEY);
    if (localRaw) {
      const parsed = JSON.parse(localRaw) as Partial<ConnectionConfig>;
      return {
        baseUrl: typeof parsed.baseUrl === "string" ? parsed.baseUrl : "",
        token: typeof parsed.token === "string" ? parsed.token : "",
        remember: true,
      };
    }
  } catch {
    // Ignore storage errors
  }
  return { baseUrl: "", token: "", remember: false };
}

export function saveConnection(config: ConnectionConfig): void {
  purgeLegacyCache();
  const payload = JSON.stringify({
    baseUrl: config.baseUrl,
    token: config.token,
  });
  try {
    if (config.remember) {
      sessionStorage.removeItem(CONNECTION_KEY);
      localStorage.setItem(CONNECTION_KEY, payload);
    } else {
      localStorage.removeItem(CONNECTION_KEY);
      sessionStorage.setItem(CONNECTION_KEY, payload);
    }
  } catch {
    // Ignore storage errors
  }
}

export function clearConnection(): void {
  purgeLegacyCache();
  try {
    sessionStorage.removeItem(CONNECTION_KEY);
    localStorage.removeItem(CONNECTION_KEY);
  } catch {
    // Ignore storage errors
  }
}

export function getThemePreference(): ThemePreference {
  try {
    const val = localStorage.getItem(COLOR_SCHEME_KEY);
    if (val === "light" || val === "dark") return val;
  } catch {
    // Ignore storage errors
  }
  return "system";
}

export function applyThemePreference(pref: ThemePreference): void {
  const meta = document.querySelector<HTMLMetaElement>('meta[name="color-scheme"]');
  if (pref === "system") {
    try {
      localStorage.removeItem(COLOR_SCHEME_KEY);
    } catch {
      // Ignore
    }
    if (meta) meta.content = "light dark";
  } else {
    try {
      localStorage.setItem(COLOR_SCHEME_KEY, pref);
    } catch {
      // Ignore
    }
    if (meta) meta.content = pref;
  }
}

export function getRenderedScheme(): "light" | "dark" {
  const pref = getThemePreference();
  if (pref === "light" || pref === "dark") return pref;
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

export function toggleComfortTheme(): ThemePreference {
  const current = getRenderedScheme();
  const target: "light" | "dark" = current === "dark" ? "light" : "dark";
  const system: "light" | "dark" = window.matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark"
    : "light";
  const next: ThemePreference = target === system ? "system" : target;
  applyThemePreference(next);
  return next;
}

/**
 * Empty or whitespace-only drafts are never persisted or submitted to the backend.
 */
export function shouldPersistDraft(text: string): boolean {
  return text.trim().length > 0;
}

export type UiPermissionTier = "read_only" | "full_access";

export function permissionTierToMode(tier: UiPermissionTier): PermissionMode {
  return tier === "full_access" ? "full_access" : "ask";
}

export function modeToPermissionTier(mode: PermissionMode): UiPermissionTier {
  return mode === "full_access" ? "full_access" : "read_only";
}

export function formatRelativeTime(iso: string | null | undefined): string {
  if (!iso) return "—";
  const parsed = Date.parse(iso);
  if (Number.isNaN(parsed)) return iso;
  const diffSec = Math.max(0, Math.floor((Date.now() - parsed) / 1000));
  if (diffSec < 60) return `${diffSec}s ago`;
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  return `${diffDay}d ago`;
}
