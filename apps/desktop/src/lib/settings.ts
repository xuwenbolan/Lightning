// The text fields of Settings: what is wrong with a draft, and what of it may be saved.
// Switches and pop-ups cannot hold a bad value; free text can, and a bad URL saved to
// config.toml is at best ignored at the next start.
import type { AppConfig, HotkeyConfig } from "./tauri/index.ts";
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
  /** The manual proxy: a bad address, a password in it, or none while the mode needs one. */
  proxyUrl: ProxyAddressProblem | "required";
  /** The manual proxy's user name holds `:`, `@` or `/`. */
  proxyUser: "invalid" | null;
  relayUrl: UrlProblem | null;
  updaterMirror: UrlProblem | null;
  updaterProxy: UrlProblem | null;
}

export function settingsProblems(draft: AppConfig): SettingsProblems {
  return {
    deviceName: cleanDeviceName(draft.device_name) === null ? "empty" : null,
    proxyUrl:
      proxyAddressProblem(draft.network.proxy.manual_url) ??
      (draft.network.proxy.mode === "manual" && draft.network.proxy.manual_url.trim() === ""
        ? "required"
        : null),
    proxyUser: usernameProblem(draft.network.proxy.username) ? "invalid" : null,
    relayUrl: urlProblem(draft.network.custom_relay_url ?? ""),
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
  const proxy = draft.network.proxy;
  const manualUrl = problems.proxyUrl
    ? saved.network.proxy.manual_url
    : proxy.manual_url.trim();
  // Blank is "not set" (left out, as Rust leaves it out): the device name is what others see.
  const { display_name: typedName, ...rest } = draft;
  const displayName = cleanDeviceName(typedName ?? "");
  return {
    ...rest,
    ...(displayName === null ? {} : { display_name: displayName }),
    device_name: problems.deviceName
      ? saved.device_name
      : (cleanDeviceName(draft.device_name) ?? saved.device_name),
    network: {
      ...draft.network,
      custom_relay_url: problems.relayUrl
        ? saved.network.custom_relay_url
        : optional(draft.network.custom_relay_url),
      proxy: {
        ...proxy,
        manual_url: manualUrl,
        // Manual without a usable address cannot be saved: the mode waits for the address.
        mode: proxy.mode === "manual" && manualUrl === "" ? saved.network.proxy.mode : proxy.mode,
        username: problems.proxyUser ? saved.network.proxy.username : proxy.username.trim(),
      },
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
    display_name: keep(draft.display_name, before.display_name, after.display_name),
    network: {
      ...after.network,
      proxy: {
        ...after.network.proxy,
        manual_url: keep(
          draft.network.proxy.manual_url,
          before.network.proxy.manual_url,
          after.network.proxy.manual_url,
        ),
        username: keep(
          draft.network.proxy.username,
          before.network.proxy.username,
          after.network.proxy.username,
        ),
        // A manual mode still waiting for its address stays picked.
        mode:
          draft.network.proxy.mode === "manual" && after.network.proxy.mode !== "manual"
            ? draft.network.proxy.mode
            : after.network.proxy.mode,
      },
      custom_relay_url: keep(
        draft.network.custom_relay_url,
        before.network.custom_relay_url,
        after.network.custom_relay_url,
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

export type ProxyAddressProblem = "scheme" | "password" | null;

const PROXY_SCHEME = /^(https?|socks5h?):\/\/[^/\s]/i;

/**
 * The manual proxy address as the core checks it: `http://`, `https://`, `socks5://` or
 * `socks5h://` and a host; a user name may be in it, a password may not (it belongs in the
 * keychain). Blank is fine here (the mode decides whether it is needed).
 */
export function proxyAddressProblem(raw: string): ProxyAddressProblem {
  const text = raw.trim();
  if (text === "") return null;
  if (!PROXY_SCHEME.test(text) || /\s/.test(text)) return "scheme";
  let url: URL;
  try {
    // `URL` does not know socks5: parse it as http to read the parts.
    url = new URL(text.replace(/^socks5h?:/i, "http:"));
  } catch {
    return "scheme";
  }
  if (url.hostname === "") return "scheme";
  return url.password !== "" ? "password" : null;
}

export const isSocks = (raw: string) => /^socks5h?:\/\//i.test(raw.trim());

/** The user name field: what the core refuses in it. */
export const usernameProblem = (raw: string) => /[:@/]/.test(raw);

function proxyHost(raw: string): string | null {
  try {
    return new URL(raw.trim().replace(/^socks5h?:/i, "http:")).hostname;
  } catch {
    return null;
  }
}

const LOOPBACK = /^(localhost|127(?:\.\d{1,3}){3}|\[::1\]|::1)$/i;

/**
 * Whether a password for this proxy would travel unencrypted: anything but `https://` that is
 * not on this computer (SOCKS5 user/password authentication is clear text too). The core says
 * the same in `ProxyCredentials.password_in_clear` once the address is saved.
 */
export function passwordInClear(raw: string): boolean {
  const text = raw.trim();
  if (text === "" || /^https:\/\//i.test(text)) return false;
  const host = proxyHost(text);
  return host !== null && !LOOPBACK.test(host);
}
