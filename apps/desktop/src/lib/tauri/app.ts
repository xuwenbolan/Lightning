// Window and startup commands.
import { invoke } from "@tauri-apps/api/core";
import { isTauri, mockState } from "./runtime.ts";
import type { AppBootstrapState, ShortcutErrors, StartupNotice } from "./types.ts";

export const appApi = {
  async getAppState(): Promise<AppBootstrapState> {
    if (!isTauri()) return structuredClone(mockState);
    return invoke<AppBootstrapState>("get_app_state");
  },
  /** Unregister (or re-register) both global shortcuts, e.g. while a recorder captures a combo. */
  async setShortcutsSuspended(suspended: boolean): Promise<ShortcutErrors> {
    if (!isTauri()) return mockState.shortcut_errors;
    return invoke<ShortcutErrors>("set_shortcuts_suspended", { suspended });
  },
  /** Paths waiting for Quick Send (absolute, de-duplicated, arrival order); empties the queue. */
  async takeQuickSendPaths(): Promise<string[]> {
    if (!isTauri()) return [];
    return invoke<string[]>("take_quick_send_paths");
  },
  /** Hide the calling window the way Rust does (emits `window-hidden`, returns focus on macOS). */
  async hideCurrentWindow(): Promise<void> {
    if (!isTauri()) return;
    return invoke("hide_current_window");
  },
  async getStartupNotices(): Promise<StartupNotice[]> {
    if (!isTauri()) return [];
    return invoke<StartupNotice[]>("get_startup_notices");
  },
};
