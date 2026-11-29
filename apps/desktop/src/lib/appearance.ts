// What a window must know before its first frame. The settings arrive with the async bootstrap,
// so the few that shape the empty window are also kept in localStorage: main.tsx applies them
// before the first render and the window never opens in the wrong theme. All three windows share
// the store (same origin).
//
// The window material is deliberately not remembered: until the bootstrap says what is behind
// the webview, the window paints itself opaque (see `data-material` in index.css).

export interface LaunchHints {
  /** `AppConfig.theme`: "system", "light" or "dark". */
  theme: string;
  /** Onboarding is done, so the main window opens with its sidebar. */
  onboarded: boolean;
}

const STORAGE_KEY = "lightning.launch";

/** Whether the app draws dark, given the theme setting and the OS appearance. */
export function resolveDark(theme: string, systemDark: boolean): boolean {
  return theme === "dark" || (theme === "system" && systemDark);
}

/** Decode stored hints; anything unreadable counts as "nothing stored". */
export function parseLaunchHints(raw: string | null): LaunchHints | null {
  if (!raw) return null;
  try {
    const value: unknown = JSON.parse(raw);
    if (typeof value !== "object" || value === null) return null;
    const { theme, onboarded } = value as Record<string, unknown>;
    if (typeof theme !== "string") return null;
    return { theme, onboarded: onboarded === true };
  } catch {
    return null;
  }
}

export function readLaunchHints(): LaunchHints | null {
  try {
    return parseLaunchHints(window.localStorage.getItem(STORAGE_KEY));
  } catch {
    // Storage can be unavailable; the bootstrap state still arrives.
    return null;
  }
}

export function rememberLaunchHints(hints: LaunchHints): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(hints));
  } catch {
    // Only the first frame of the next launch depends on it.
  }
}

/** Put the theme class on <html>. */
export function applyTheme(root: HTMLElement, theme: string, systemDark: boolean): void {
  root.classList.toggle("dark", resolveDark(theme, systemDark));
}

/**
 * The `data-material` value for what the shell reports is behind the webview. The windows are
 * transparent, so only a confirmed "native" may let a surface go unpainted; a shell that does
 * not report the material at all gets opaque surfaces.
 */
export function resolveMaterial(reported: unknown): "native" | "solid" {
  return reported === "native" ? "native" : "solid";
}
