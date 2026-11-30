// Settings, onboarding, diagnostics and updates.
import { invoke } from "@tauri-apps/api/core";
import { call, isTauri, mockState } from "./runtime.ts";
import type { AppConfig, ConfigApplied, HotkeyConfig, InstallOutcome, LocaleSetting, UpdateStatus } from "./types.ts";

export const settingsApi = {
  /** Always send the whole config: a field left out silently takes its default in Rust. */
  async updateConfig(config: AppConfig): Promise<ConfigApplied> {
    if (!isTauri()) {
      mockState.config = { ...config, storage: mockState.config.storage };
      return { material: mockState.material, shortcut_errors: mockState.shortcut_errors };
    }
    return invoke<ConfigApplied>("update_config", { config });
  },
  async completeOnboarding(payload: {
    device_name: string;
    locale: LocaleSetting;
    shortcuts: HotkeyConfig;
    telemetry_enabled: boolean;
    autostart: boolean;
    /** "Your name"; null: not set (the device name is shown). */
    display_name: string | null;
    share_identity: boolean;
  }): Promise<AppConfig> {
    if (!isTauri()) {
      mockState.config = {
        ...mockState.config,
        autostart: payload.autostart,
        device_name: payload.device_name,
        display_name: payload.display_name ?? undefined,
        privacy: { ...mockState.config.privacy, share_identity: payload.share_identity },
        locale: payload.locale,
        shortcuts: payload.shortcuts,
        telemetry: { ...mockState.config.telemetry, enabled: payload.telemetry_enabled },
        onboarding_completed: true,
      };
      return mockState.config;
    }
    return invoke<AppConfig>("complete_onboarding", { payload });
  },
  exportDiagnostics(dest_zip: string): Promise<number> {
    return call<number>("export_diagnostics", { destZip: dest_zip });
  },
  registerWin11ContextMenu(enable: boolean): Promise<void> {
    return call("register_win11_context_menu", { enable });
  },
  checkForUpdates(): Promise<string | null> {
    return call<string | null>("check_for_updates");
  },
  /**
   * `force: false` waits for running transfers ("deferred", installed by itself when they have
   * ended); `force: true` installs now.
   */
  applyPendingUpdate(force: boolean): Promise<InstallOutcome> {
    return call<InstallOutcome>("apply_pending_update", { force });
  },
  async getUpdateStatus(): Promise<UpdateStatus> {
    if (!isTauri()) return structuredClone(mockState.update);
    return invoke<UpdateStatus>("get_update_status");
  },
  /** Take back "install when the transfers have ended"; the update stays ready. */
  cancelPendingUpdate(): Promise<UpdateStatus> {
    return call<UpdateStatus>("cancel_pending_update");
  },
};
