import type { GoalSnapshot, PermissionMode } from "@gesang/sdk";

export type ThemePreference = "system" | "light" | "dark";

export interface ConnectionConfig {
  baseUrl: string;
  token: string;
}

const GOALS_CACHE_KEY = "gesang.goals.cache.v1";
const CONNECTION_KEY = "gesang.connection.v1";
const COLOR_SCHEME_KEY = "color-scheme";

export function loadCachedGoals(): GoalSnapshot[] {
  try {
    const raw = localStorage.getItem(GOALS_CACHE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    return Array.isArray(parsed) ? (parsed as GoalSnapshot[]) : [];
  } catch {
    return [];
  }
}

export function saveCachedGoals(goals: GoalSnapshot[]): void {
  try {
    localStorage.setItem(GOALS_CACHE_KEY, JSON.stringify(goals.slice(0, 50)));
  } catch {
    // Ignore storage quota errors
  }
}

export function loadConnection(): ConnectionConfig {
  try {
    const raw = localStorage.getItem(CONNECTION_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<ConnectionConfig>;
      return {
        baseUrl: typeof parsed.baseUrl === "string" ? parsed.baseUrl : "",
        token: typeof parsed.token === "string" ? parsed.token : "",
      };
    }
  } catch {
    // Ignore storage errors
  }
  return { baseUrl: "", token: "" };
}

export function saveConnection(config: ConnectionConfig): void {
  try {
    localStorage.setItem(CONNECTION_KEY, JSON.stringify(config));
  } catch {
    // Ignore storage errors
  }
}

export function clearConnection(): void {
  try {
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

export function modeToPermissionTier(mode: PermissionMode | undefined): UiPermissionTier {
  return mode === "full_access" ? "full_access" : "read_only";
}
