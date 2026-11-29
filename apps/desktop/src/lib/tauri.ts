import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type ShareMode = "p2p_instant" | "p2p_seeding" | "open_list_archive";
export type ArchiveEncryption = "e2ee" | "plain_direct";
export type ShareStatus = "active" | "completed" | "expired" | "revoked" | "failed";
export type ChannelKind =
  "lan_direct" | "p2p_direct" | "relay" | "open_list" | "lan_bridge" | "unknown";

export interface HotkeyConfig {
  clipboard_popup: string;
  quick_send: string;
}

export interface OpenListConfig {
  endpoint_url: string;
  username: string;
  password: string;
  base_dir: string;
  public_base_url: string | null;
  proxy_url: string | null;
}

export interface AppConfig {
  device_id: string;
  device_name: string;
  locale: string;
  onboarding_completed: boolean;
  theme: string;
  native_vibrancy: boolean;
  autostart: boolean;
  download_dir: string;
  shortcuts: HotkeyConfig;
  bridge: {
    enabled: boolean;
    port: number;
    enable_mdns: boolean;
    enable_tls: boolean;
    allow_insecure_http_bearer: boolean;
  };
  network: {
    custom_relay_url: string | null;
  };
  openlist: OpenListConfig;
  telemetry: {
    enabled: boolean;
    install_id: string;
    endpoint_url: string | null;
  };
  updater: {
    auto_check_and_download: boolean;
    custom_endpoint_url: string | null;
    mirror_prefix: string | null;
    proxy_url: string | null;
  };
  clipboard: {
    enabled: boolean;
    sync_with_trusted_devices: boolean;
    sync_via_openlist: boolean;
    max_history: number;
  };
}

export interface AppBootstrapState {
  node_id: string;
  bridge_port: number | null;
  app_version: string;
  platform: string;
  config: AppConfig;
  pending_update_version: string | null;
}

export type ShareControlScope = "lightning_enforced" | "open_list_native";

export interface ShareRecord {
  id: string;
  mode: ShareMode;
  control_scope: ShareControlScope;
  name: string;
  source_paths: string[];
  total_bytes: number;
  file_count: number;
  policy: {
    expires_at: string | null;
    max_downloads: number | null;
    burn_after_read: boolean;
  };
  downloads: number;
  status: ShareStatus;
  share_uri: string;
  blob_hash: string | null;
  remote_path: string | null;
  encryption: ArchiveEncryption | null;
  created_at: string;
}

export interface TransferProgressEvent {
  task_id: string;
  direction: "send" | "receive";
  name: string;
  bytes_done: number;
  total_bytes: number;
  speed_bps: number;
  channel: ChannelKind;
  rtt_ms: number | null;
  state: "queued" | "connecting" | "transferring" | "paused" | "completed" | "failed" | "cancelled";
  error: string | null;
  updated_at: string;
  /** Local file or top-level folder; absent while receiving and on old records. */
  local_path?: string | null;
}

/** URL of the OS-rendered preview for a file the app sent or received (`thumb` scheme). */
export function thumbnailSrc(path: string, sizePx: number): string {
  return `${convertFileSrc(path, "thumb")}?size=${sizePx}`;
}

export interface ClipboardItem {
  id: string;
  kind: "text" | "image_png" | "file_ref";
  content_hash: string;
  text: string | null;
  image_b64: string | null;
  file_name: string | null;
  size_bytes: number;
  source_device_id: string;
  source_device_name: string;
  pinned: boolean;
  created_at: string;
}

export type DevicePlatform = "windows" | "mac_os" | "ios" | "android" | "linux" | "unknown";

export interface TrustedDevice {
  id: string;
  name: string;
  platform: DevicePlatform;
  iroh_node_id: string | null;
  auto_accept_files: boolean;
  sync_clipboard: boolean;
  last_seen_at: string | null;
  created_at: string;
}

/** Live reachability of a trusted device (mirrors `lightning_proto::DevicePresence`). */
export interface DevicePresence {
  device_id: string;
  online: boolean;
  channel: ChannelKind;
  rtt_ms: number | null;
  checked_at: string;
}

/** Mirrors `lightning_core::AppEvent` (serde tag = "event"). */
export type AppEvent =
  | ({ event: "transfer_progress" } & TransferProgressEvent)
  | ({ event: "share_updated" } & ShareRecord)
  | ({ event: "clipboard_received" } & ClipboardItem)
  | {
      event: "channel_advice";
      task_id: string;
      channel: ChannelKind;
      rtt_ms: number | null;
      suggest_openlist: boolean;
    }
  | { event: "update_ready"; version: string }
  | { event: "device_presence"; devices: DevicePresence[] }
  | { event: "outbox_updated"; items: OutboxItem[] };

/** A file queued for a bridge-paired phone (mirrors `lightning_proto::OutboxItem`). */
export interface OutboxItem {
  id: string;
  target_device_id: string;
  name: string;
  size_bytes: number;
  path: string;
  is_temp_archive: boolean;
  downloads: number;
  last_downloaded_at: string | null;
  created_at: string;
}

/** Mirrors `lightning_core::PairLink`. */
export interface PairLink {
  address: string;
  url: string;
  qr_svg: string;
}

export interface PairingInfo {
  device: TrustedDevice;
  bearer_token: string;
  device_key_hex: string;
  bridge_port: number;
  tls_enabled: boolean;
  tls_fingerprint: string | null;
  local_host_hint: string;
  pair_links: PairLink[];
}

export const isTauri = () => typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

const mockState: AppBootstrapState = {
  node_id: "demo-node-ed25519-preview",
  bridge_port: 53318,
  app_version: "0.1.0",
  platform: "windows",
  pending_update_version: null,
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
    network: { custom_relay_url: null },
    openlist: {
      endpoint_url: "",
      username: "",
      password: "",
      base_dir: "lightning-drop",
      public_base_url: null,
      proxy_url: null,
    },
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
      sync_via_openlist: false,
      max_history: 100,
    },
  },
};

export const api = {
  async getAppState(): Promise<AppBootstrapState> {
    if (!isTauri()) return structuredClone(mockState);
    return invoke<AppBootstrapState>("get_app_state");
  },
  async updateConfig(config: AppConfig): Promise<void> {
    if (!isTauri()) {
      mockState.config = config;
      return;
    }
    return invoke("update_config", { config });
  },
  async completeOnboarding(payload: {
    device_name: string;
    locale: string;
    shortcuts: HotkeyConfig;
    telemetry_enabled: boolean;
    autostart: boolean;
  }): Promise<AppConfig> {
    if (!isTauri()) {
      mockState.config = {
        ...mockState.config,
        autostart: payload.autostart,
        device_name: payload.device_name,
        locale: payload.locale,
        shortcuts: payload.shortcuts,
        telemetry: { ...mockState.config.telemetry, enabled: payload.telemetry_enabled },
        onboarding_completed: true,
      };
      return mockState.config;
    }
    return invoke<AppConfig>("complete_onboarding", { payload });
  },
  async createShare(req: {
    paths: string[];
    mode: ShareMode;
    encryption?: ArchiveEncryption;
    password?: string;
    ttl_hours?: number;
    max_downloads?: number;
    burn_after_read: boolean;
  }): Promise<ShareRecord> {
    return invoke<ShareRecord>("create_share", { req });
  },
  async receiveTicket(ticket: string, password?: string, dest_dir?: string): Promise<string[]> {
    return invoke<string[]>("receive_ticket", {
      ticket,
      password: password || null,
      destDir: dest_dir || null,
    });
  },
  async revokeShare(share_id: string): Promise<boolean> {
    return invoke<boolean>("revoke_share", { shareId: share_id });
  },
  async listShares(): Promise<ShareRecord[]> {
    if (!isTauri()) return [];
    return invoke<ShareRecord[]>("list_shares");
  },
  async listTransfers(): Promise<TransferProgressEvent[]> {
    if (!isTauri()) return [];
    return invoke<TransferProgressEvent[]>("list_transfers");
  },
  async listClipboard(): Promise<ClipboardItem[]> {
    if (!isTauri()) return [];
    return invoke<ClipboardItem[]>("list_clipboard");
  },
  async pushLocalClipboard(text: string): Promise<ClipboardItem | null> {
    return invoke<ClipboardItem | null>("push_local_clipboard", { text });
  },
  async setClipboardPinned(id: string, pinned: boolean): Promise<boolean> {
    return invoke<boolean>("set_clipboard_pinned", { id, pinned });
  },
  async deleteClipboard(id: string): Promise<boolean> {
    return invoke<boolean>("delete_clipboard", { id });
  },
  async pairBridgeDevice(name: string, platform: "ios" | "android"): Promise<PairingInfo> {
    return invoke<PairingInfo>("pair_bridge_device", { name, platform });
  },
  async queueForPhone(deviceId: string, paths: string[]): Promise<OutboxItem[]> {
    return invoke<OutboxItem[]>("queue_for_phone", { deviceId, paths });
  },
  async listOutbox(): Promise<OutboxItem[]> {
    if (!isTauri()) return [];
    return invoke<OutboxItem[]>("list_outbox");
  },
  async removeOutboxItem(id: string): Promise<boolean> {
    return invoke<boolean>("remove_outbox_item", { id });
  },
  async listDevices(): Promise<TrustedDevice[]> {
    if (!isTauri()) return [];
    return invoke<TrustedDevice[]>("list_devices");
  },
  async removeDevice(id: string): Promise<boolean> {
    return invoke<boolean>("remove_device", { id });
  },
  async getDeviceCode(): Promise<string> {
    if (!isTauri()) return "lightning://device/v1/preview";
    return invoke<string>("get_device_code");
  },
  async pairDesktop(code: string): Promise<TrustedDevice> {
    return invoke<TrustedDevice>("pair_desktop", { code });
  },
  async setDeviceOptions(
    id: string,
    autoAcceptFiles: boolean,
    syncClipboard: boolean,
  ): Promise<boolean> {
    return invoke<boolean>("set_device_options", { id, autoAcceptFiles, syncClipboard });
  },
  async sendToDevice(deviceId: string, paths: string[]): Promise<ShareRecord> {
    return invoke<ShareRecord>("send_to_device", { deviceId, paths });
  },
  async listDevicePresence(): Promise<DevicePresence[]> {
    if (!isTauri()) return [];
    return invoke<DevicePresence[]>("list_device_presence");
  },
  async refreshDevicePresence(): Promise<DevicePresence[]> {
    if (!isTauri()) return [];
    return invoke<DevicePresence[]>("refresh_device_presence");
  },
  async testOpenList(config: OpenListConfig): Promise<void> {
    return invoke("test_openlist", { config });
  },
  async exportDiagnostics(dest_zip: string): Promise<number> {
    return invoke<number>("export_diagnostics", { destZip: dest_zip });
  },
  async registerWin11ContextMenu(enable: boolean): Promise<void> {
    return invoke("register_win11_context_menu", { enable });
  },
  async checkForUpdates(): Promise<string | null> {
    return invoke<string | null>("check_for_updates");
  },
  async applyPendingUpdate(force: boolean): Promise<boolean> {
    return invoke<boolean>("apply_pending_update", { force });
  },
  async onCoreEvent(cb: (payload: AppEvent) => void): Promise<UnlistenFn> {
    if (!isTauri()) return () => {};
    return listen<AppEvent>("lightning://event", (e) => cb(e.payload));
  },
  async onQuickSendPaths(cb: (paths: string[]) => void): Promise<UnlistenFn> {
    if (!isTauri()) return () => {};
    return listen<string[]>("lightning://quick-send-paths", (e) => cb(e.payload));
  },
};
