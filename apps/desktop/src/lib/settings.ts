// The text fields of Settings: what is wrong with a draft, and what of it may be saved.
// Switches and pop-ups cannot hold a bad value; free text can, and a bad URL saved to
// config.toml is at best ignored at the next start.
import type { AppConfig, HotkeyConfig } from "./tauri.ts";
import {
  cleanDeviceName,
  HTTPS_ONLY,
  PROXY_SCHEMES,
  urlProblem,
  type UrlProblem,
} from "./validate.ts";

/** The validated fields. Each maps to one text field of the Settings page. */
export interface SettingsProblems {
  deviceName: "empty" | null;
  relayUrl: UrlProblem | null;
  openlistUrl: UrlProblem | null;
  openlistSiteUrl: UrlProblem | null;
  updaterMirror: UrlProblem | null;
  updaterProxy: UrlProblem | null;
}

export function settingsProblems(draft: AppConfig): SettingsProblems {
  return {
    deviceName: cleanDeviceName(draft.device_name) === null ? "empty" : null,
    relayUrl: urlProblem(draft.network.custom_relay_url ?? ""),
    openlistUrl: urlProblem(draft.openlist.endpoint_url),
    openlistSiteUrl: urlProblem(draft.openlist.public_base_url ?? ""),
    updaterMirror: urlProblem(draft.updater.mirror_prefix ?? "", HTTPS_ONLY),
    updaterProxy: urlProblem(draft.updater.proxy_url ?? "", PROXY_SCHEMES),
  };
}

export const hasProblems = (problems: SettingsProblems) =>
  Object.values(problems).some((problem) => problem !== null);

const optional = (text: string | null) => text?.trim() || null;

/**
 * The config to save for a draft: text trimmed, and every field that fails validation left at
 * its last saved value, so one bad field never blocks (or rides along with) another change.
 */
export function settingsToSave(draft: AppConfig, saved: AppConfig): AppConfig {
  const problems = settingsProblems(draft);
  return {
    ...draft,
    device_name: problems.deviceName
      ? saved.device_name
      : (cleanDeviceName(draft.device_name) ?? saved.device_name),
    network: {
      ...draft.network,
      custom_relay_url: problems.relayUrl
        ? saved.network.custom_relay_url
        : optional(draft.network.custom_relay_url),
    },
    openlist: {
      ...draft.openlist,
      endpoint_url: problems.openlistUrl
        ? saved.openlist.endpoint_url
        : draft.openlist.endpoint_url.trim(),
      username: draft.openlist.username.trim(),
      base_dir: draft.openlist.base_dir.trim(),
      public_base_url: problems.openlistSiteUrl
        ? saved.openlist.public_base_url
        : optional(draft.openlist.public_base_url),
    },
    updater: {
      ...draft.updater,
      mirror_prefix: problems.updaterMirror
        ? saved.updater.mirror_prefix
        : optional(draft.updater.mirror_prefix),
      proxy_url: problems.updaterProxy
        ? saved.updater.proxy_url
        : optional(draft.updater.proxy_url),
    },
  };
}

/**
 * The draft after the saved config changed underneath it (a save of this page, the revert of a
 * shortcut): the saved config, with the text the user has typed and not saved yet put back on
 * top. Only text fields can hold unsaved input; every other setting is saved the moment it is
 * changed, so it is taken from `after`.
 */
export function rebaseDraft(draft: AppConfig, before: AppConfig, after: AppConfig): AppConfig {
  const keep = <T>(typed: T, was: T, now: T) => (typed === was ? now : typed);
  return {
    ...after,
    device_name: keep(draft.device_name, before.device_name, after.device_name),
    network: {
      ...after.network,
      custom_relay_url: keep(
        draft.network.custom_relay_url,
        before.network.custom_relay_url,
        after.network.custom_relay_url,
      ),
    },
    openlist: {
      ...after.openlist,
      endpoint_url: keep(
        draft.openlist.endpoint_url,
        before.openlist.endpoint_url,
        after.openlist.endpoint_url,
      ),
      username: keep(draft.openlist.username, before.openlist.username, after.openlist.username),
      // Write-only: whatever is in the field has not been sent yet.
      password: draft.openlist.password,
      base_dir: keep(draft.openlist.base_dir, before.openlist.base_dir, after.openlist.base_dir),
      public_base_url: keep(
        draft.openlist.public_base_url,
        before.openlist.public_base_url,
        after.openlist.public_base_url,
      ),
    },
    updater: {
      ...after.updater,
      mirror_prefix: keep(
        draft.updater.mirror_prefix,
        before.updater.mirror_prefix,
        after.updater.mirror_prefix,
      ),
      proxy_url: keep(draft.updater.proxy_url, before.updater.proxy_url, after.updater.proxy_url),
    },
  };
}

/** Whether two configs would be saved as the same file. */
export const sameConfig = (a: AppConfig, b: AppConfig) => JSON.stringify(a) === JSON.stringify(b);

/** Mirrors `HotkeyConfig::default()` in lightning-core. `platform` is the bootstrap state's. */
export function defaultShortcuts(platform: string): HotkeyConfig {
  const mod = platform === "macos" ? "Cmd" : "Ctrl";
  return { clipboard_popup: `${mod}+Shift+V`, quick_send: `${mod}+Shift+L` };
}
