// The command and event plumbing every feature file uses, and the browser preview's state.
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type { AppError } from "../errors.ts";
import type { AppBootstrapState, StorageBackendView, WindowLabel } from "./types.ts";

export const isTauri = () => typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** Label of the window this webview lives in ("main" in the browser preview). */
export function currentWindowLabel(): WindowLabel {
  return isTauri() ? (getCurrentWindow().label as WindowLabel) : "main";
}

export const mockState: AppBootstrapState = {
  node_id: "demo-node-ed25519-preview",
  bridge_port: 53318,
  app_version: "0.2.0",
  platform: "windows",
  pending_update_version: null,
  update: {
    phase: "unavailable",
    unavailable_reason: "dev_build",
    version: null,
    notes: null,
    downloaded_bytes: 0,
    total_bytes: null,
    install_deferred: false,
    last_checked_at: null,
    last_error: null,
  },
  material: "solid",
  shortcut_errors: { clipboard_popup: null, quick_send: null },
  config: {
    device_id: "00000000-0000-0000-0000-000000000001",
    device_name: "Lightning-Preview",
    locale: "auto",
    onboarding_completed: false,
    theme: "system",
    native_vibrancy: true,
    autostart: false,
    download_dir: "./downloads",
    shortcuts: { clipboard_popup: "Ctrl+Shift+V", quick_send: "Ctrl+Shift+L" },
    bridge: {
      enabled: true,
      port: 53318,
      enable_mdns: true,
      enable_tls: true,
      allow_insecure_http_bearer: false,
    },
    network: {
      custom_relay_url: null,
      lan_discovery: true,
      proxy: {
        mode: "auto",
        manual_url: "",
        relay: "auto",
        p2p_direct: true,
        no_proxy: [],
        username: "",
        probe: true,
        cache_ttl_secs: 6 * 60 * 60,
        rules: [],
      },
      relays: [],
      default_relays: true,
      quic_windows: "long_range",
      congestion_control: "cubic",
      parallel_streams: 4,
    },
    storage: { backends: [] },
    telemetry: {
      enabled: false,
      install_id: "00000000-0000-0000-0000-000000000002",
      endpoint_url: null,
    },
    updater: {
      auto_check_and_download: true,
      custom_endpoint_url: null,
      mirror_prefix: null,
      proxy_url: null,
    },
    clipboard: {
      enabled: true,
      sync_with_trusted_devices: true,
      max_history: 100,
    },
    privacy: { share_identity: true, share_presence: true },
    receive: { requests_from: "people_and_senders", auto_accept_max_bytes: 2 * 1024 ** 3 },
    notifications: { transfer_received: true },
  },
};

export function mockStorage(): { default: string | null; backends: StorageBackendView[] } {
  const { storage } = mockState.config;
  return {
    default: storage.default ?? null,
    backends: storage.backends.map((b) => ({ ...b, has_password: false })),
  };
}

/** A command. In the browser preview there is no core to ask, and the caller is told so. */
export function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauri()) {
    const preview: AppError = { code: "internal", message: "not available in the browser preview" };
    return Promise.reject(preview);
  }
  return invoke<T>(command, args);
}

/** Result of a command the shell may not have: `ABSENT` when it does not exist. */
export const ABSENT = Symbol("command absent");
const absentCommands = new Set<string>();

/**
 * A command that an older (or not yet merged) shell does not register. Tauri rejects an
 * unknown command with "Command <name> not found", or, once the app has an ACL manifest, with
 * "Command <name> not allowed by ACL" (a debug build appends which window and permission);
 * that answer is remembered and reported as `ABSENT`, so the caller can fall back. Every other
 * rejection is a real failure.
 */
export async function callOptional<T>(
  command: string,
  args?: Record<string, unknown>,
): Promise<T | typeof ABSENT> {
  if (!isTauri() || absentCommands.has(command)) return ABSENT;
  try {
    return await invoke<T>(command, args);
  } catch (error) {
    const unknown =
      typeof error === "string" &&
      (error === `Command ${command} not found` ||
        error.startsWith(`Command ${command} not allowed by ACL`));
    if (!unknown) throw error;
    absentCommands.add(command);
    return ABSENT;
  }
}

export function on<T>(event: string, cb: (payload: T) => void): Promise<UnlistenFn> {
  if (!isTauri()) return Promise.resolve(() => {});
  return listen<T>(event, (e) => cb(e.payload));
}
