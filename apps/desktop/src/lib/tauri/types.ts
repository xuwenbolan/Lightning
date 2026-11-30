// Hand-written mirror of the Rust serde types and the commands of `src-tauri/src/commands/`.
// Keep it exact: a field here is a field there, with the same name and optionality.
import { convertFileSrc } from "@tauri-apps/api/core";
import type { ErrorCode } from "../errors.ts";

export type ShareMode = "p2p_instant" | "p2p_seeding" | "open_list_archive";
export type ArchiveEncryption = "e2ee" | "plain_direct";
export type ShareStatus = "active" | "completed" | "expired" | "revoked" | "failed";
export type ChannelKind =
  "lan_direct" | "p2p_direct" | "relay" | "open_list" | "lan_bridge" | "unknown";

export interface HotkeyConfig {
  clipboard_popup: string;
  quick_send: string;
}

/** Mirrors `lightning_core::StorageKind`. */
export type StorageKind = "webdav" | "openlist";

/**
 * Mirrors `lightning_core::StorageBackendConfig`: one `[[storage.backends]]` entry. No
 * password: it lives in the system keychain and is set through `saveStorageBackend` or
 * `setStoragePassword`, never read back.
 */
export interface StorageBackendConfig {
  /** Random, fixed once created. The nil UUID asks `saveStorageBackend` for a new backend. */
  id: string;
  kind: StorageKind;
  /** Shown on this device only. */
  label: string;
  /** The WebDAV address, e.g. `https://pan.example.com/dav`. */
  endpoint_url: string;
  username: string;
  base_dir: string;
  /** OpenList only: its site address, when not the WebDAV address without `/dav`. */
  site_url?: string | null;
  proxy_url?: string | null;
  /**
   * Accept an `http://` server that is not on this machine or the local network (the password
   * would cross the internet unencrypted). Rust leaves the key out while it is off.
   */
  allow_insecure_http?: boolean;
}

/** Mirrors `lightning_core::StorageConfig` (`[storage]`). */
export interface StorageConfig {
  /** The backend cloud delivery uses; absent when none is set up. */
  default?: string | null;
  backends: StorageBackendConfig[];
}

/** Mirrors `lightning_secrets::SecretBackend`: where passwords are kept. */
export type SecretBackend = "keychain" | "credential_manager" | "file" | "memory";

/** Mirrors `lightning_core::StorageBackendView`. */
export interface StorageBackendView extends StorageBackendConfig {
  /** Whether a password is stored for it. */
  has_password: boolean;
}

/** Mirrors `lightning_core::StorageSettings`: what Settings shows about cloud storage. */
export interface StorageSettings {
  default: string | null;
  backends: StorageBackendView[];
  secret_backend: SecretBackend;
  /** No system keychain here: passwords are in a file only this user can read. */
  fallback_in_use: boolean;
}

/** The id that asks for a new backend. */
export const NEW_STORAGE_ID = "00000000-0000-0000-0000-000000000000";

/** The default backend, if cloud delivery is set up. */
export function defaultStorage(storage: StorageConfig): StorageBackendConfig | null {
  const found = storage.backends.find((b) => b.id === storage.default);
  return found && found.endpoint_url.trim() !== "" ? found : null;
}

/** `AppConfig.receive.requests_from`: who may ask to send this device files. */
export type RequestPolicy =
  /** The user's People, and the people the user has downloaded a link from. */
  | "people_and_senders"
  /** Also the people who downloaded a link of the user's. */
  | "people_and_recent"
  | "people"
  /** Nobody but the user's own devices. */
  | "nobody";

/** `AppConfig.locale`. Rust stores a string; these are the values it documents. */
export type LocaleSetting = "auto" | "zh-CN" | "en-US";
/** `AppConfig.theme`. Rust stores a string; these are the values it documents. */
export type ThemeSetting = "system" | "light" | "dark";

export interface AppConfig {
  device_id: string;
  device_name: string;
  /** "Your name": what other people see. Absent (left out by Rust) = the device name is used. */
  display_name?: string | null;
  locale: LocaleSetting;
  onboarding_completed: boolean;
  theme: ThemeSetting;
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
  network: NetworkConfig;
  /** Edited through the storage commands only; `update_config` leaves it as it is. */
  storage: StorageConfig;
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
    max_history: number;
  };
  privacy: {
    /** Send this device's name and platform to the devices it talks to. */
    share_identity: boolean;
    /** Answer People's presence pings (and ping them). On for new installs and upgrades. */
    share_presence: boolean;
  };
  receive: {
    requests_from: RequestPolicy;
    /** Largest offer taken without asking from a person set to "always accept" (bytes). */
    auto_accept_max_bytes: number;
  };
  /** Stored by the shell, not the core, but read and written through the same round trip. */
  notifications: {
    /** Native notification when an inbound transfer completes. */
    transfer_received: boolean;
  };
}

/** Mirrors `lightning_netenv::ProxyMode` (`network.proxy.mode`). */
export type ProxyMode = "auto" | "system" | "manual" | "off";
/** Mirrors `lightning_netenv::RelayPolicy` (`network.proxy.relay`). */
export type RelayPolicy = "auto" | "direct" | "proxy";
/** Mirrors `lightning_netenv::RuleMode`. */
export type RuleMode = "direct" | "proxy" | "proxy_only" | "auto";

/** Mirrors `lightning_core::ProxyRuleConfig` (`[[network.proxy.rules]]`). */
export interface ProxyRuleConfig {
  /** `openlist`, `updater`, `telemetry`, `relay`, `relay:<url>` or `host:<suffix>`. */
  match: string;
  mode: RuleMode;
}

/** Mirrors `lightning_core::ProxyConfig` (`[network.proxy]`). Never holds a password. */
export interface ProxyConfig {
  mode: ProxyMode;
  /** `http://`, `https://` or `socks5h://` `host[:port]`; empty when unset. */
  manual_url: string;
  relay: RelayPolicy;
  /** Direct UDP paths between devices; off routes everything through the relay. Next start. */
  p2p_direct: boolean;
  /** Extra destinations that go direct, in `NO_PROXY` syntax. */
  no_proxy: string[];
  /** The manual proxy's user name (its password is in the keychain); empty when unset. */
  username: string;
  /** In `auto` mode, measure proxy against direct per service in the background. */
  probe: boolean;
  /** How long a measured choice is kept for a network (60 to 604800 s). */
  cache_ttl_secs: number;
  /** Not shown in Settings in this version; kept as it is on a save. */
  rules: ProxyRuleConfig[];
}

/**
 * Mirrors `lightning_core::RelayEntry`. The token is never sent to the frontend (it lives in the
 * keychain: `setRelayToken`), so the config only carries the address.
 */
export interface RelayEntry {
  url: string;
}

/** Mirrors `lightning_core::QuicWindows`. */
export type QuicWindows = "long_range" | "standard";
/** Mirrors `lightning_core::CongestionSetting`. */
export type CongestionControl = "cubic" | "bbr3";

/** Mirrors `lightning_core::NetworkConfig` (`[network]`). */
export interface NetworkConfig {
  /** Only this relay and no other, when set (takes the place of `relays`). */
  custom_relay_url: string | null;
  /** Find the user's other devices on the local network. */
  lan_discovery: boolean;
  proxy: ProxyConfig;
  /** More relays (at most 16), used next to n0's unless `default_relays` is off. Next start. */
  relays: RelayEntry[];
  default_relays: boolean;
  /** Next start. */
  quic_windows: QuicWindows;
  /** Next start. */
  congestion_control: CongestionControl;
  /** Streams per large file, 1 to 16; applies to the next download. */
  parallel_streams: number;
}

/** Mirrors `lightning_netenv::EffectiveProxy`. */
export type EffectiveProxy = "direct" | "system" | "pac" | "manual";
/** Mirrors `lightning_netenv::RouteKind`. */
export type RouteKind = "direct" | "proxy" | "lan" | "blocked";
/** Mirrors `lightning_netenv::RouteReason`. */
export type RouteReason =
  | "local"
  | "no_proxy_list"
  | "rule_direct"
  | "rule_proxy"
  | "rule_proxy_only"
  | "manual"
  | "service_override"
  | "off"
  | "system"
  | "env"
  | "pac"
  | "pac_pending"
  | "pac_failed"
  | "source_exception"
  | "tun"
  | "no_proxy"
  | "measured"
  | "fallback"
  | "relay_direct"
  | "socks_only";
/** Mirrors `lightning_netenv::RelayReason`. */
export type RelayReason =
  | "proxy"
  | "configured_direct"
  | "no_proxy"
  | "socks_only"
  | "local_relay"
  | "tun"
  | "measured"
  | "blocked";

/** Mirrors `lightning_netenv::NetworkStatus`: how requests leave this computer now. No credentials. */
export interface NetworkStatus {
  proxy: {
    mode: ProxyMode;
    effective: EffectiveProxy;
    /** `host:port` of the proxy in force; null for PAC and direct. */
    display: string | null;
    source: "macos" | "windows" | "env" | "desktop" | null;
    kind: "http" | "https" | "socks5" | null;
    /** The system sets a PAC/WPAD; with `effective` other than `pac` this system cannot use it. */
    pac_detected: boolean;
    reason: RouteReason;
    error_code: "proxy_unreachable" | "proxy_refused" | null;
  };
  relay: { route: RouteKind; reason: RelayReason; display: string | null };
  p2p_direct: boolean;
  /** A setting that takes effect at the next start was changed. */
  restart_required: boolean;
  tun: {
    detected: boolean;
    interface: string | null;
    fake_ip: boolean;
    lan_bypassed: boolean | null;
  };
}

/** Mirrors `lightning_core::NetworkTestRow`: one destination of a connection test. */
export interface NetworkTestRow {
  target: "relay" | "openlist" | "updater";
  /** Any HTTP answer counts as reachable. */
  ok: boolean;
  route: RouteKind;
  reason: RouteReason;
  latency_ms: number | null;
  error_code: string | null;
}

/** Mirrors `lightning_core::ConnectionTest` (`testNetwork`). */
export interface ConnectionTest {
  status: NetworkStatus;
  rows: NetworkTestRow[];
}

/** Mirrors `lightning_core::ProxyCredentials`. Never the password itself. */
export interface ProxyCredentials {
  username: string | null;
  password_saved: boolean;
  /** The password would travel unencrypted (a proxy on another machine, not over https). */
  password_in_clear: boolean;
  store: SecretBackend;
  fallback_in_use: boolean;
}

/** Mirrors `lightning_core::RelayTokenState`. */
export interface RelayTokenState {
  url: string;
  token_saved: boolean;
}

/** What is behind the webview right now: the native material (Vibrancy / Mica) or nothing. */
export type WindowMaterial = "native" | "solid";

export type ShortcutErrorKind =
  /** The combo string could not be parsed. */
  | "invalid"
  /** Same combo as the other Lightning shortcut (reported on `quick_send`). */
  | "duplicate"
  /** The OS refused it, usually because another app owns the combo. */
  | "unavailable";

export interface ShortcutError {
  kind: ShortcutErrorKind;
  /** Raw reason from the OS / plugin, in English. Localize by `kind`. */
  detail: string;
}

/** Per shortcut: `null` when it is registered (or empty, i.e. turned off). */
export interface ShortcutErrors {
  clipboard_popup: ShortcutError | null;
  quick_send: ShortcutError | null;
}

export type UpdatePhase =
  /** This build cannot update itself (`unavailable_reason`); nothing is checked or downloaded. */
  | "unavailable"
  /** Nothing to install: not checked yet, up to date, or the last attempt failed. */
  | "idle"
  | "checking"
  | "downloading"
  /** `version` is downloaded and verified, waiting to be installed. */
  | "ready"
  /** The install started; the app restarts (or exits) within seconds. */
  | "installing";

export type UpdateUnavailableReason = "not_configured" | "dev_build" | "unsupported_platform";

/** Which step of updating failed. */
export type UpdateErrorKind = "settings" | "check" | "download" | "install";

export interface UpdateStatus {
  phase: UpdatePhase;
  /** Set if and only if `phase === "unavailable"`. */
  unavailable_reason: UpdateUnavailableReason | null;
  /** The update being downloaded / ready / installing. */
  version: string | null;
  notes: string | null;
  downloaded_bytes: number;
  /** Null when the server sent no length. */
  total_bytes: number | null;
  /** Ready, and installed by itself as soon as no transfer is running. */
  install_deferred: boolean;
  /** RFC 3339 time of the last check that got an answer. */
  last_checked_at: string | null;
  /** The last failed step; `message` is English, for details only. */
  last_error: { kind: UpdateErrorKind; message: string } | null;
}

export type InstallOutcome = "installing" | "deferred" | "nothing_pending";

export interface AppBootstrapState {
  node_id: string;
  bridge_port: number | null;
  app_version: string;
  platform: string;
  config: AppConfig;
  /** `update.version` while `update.phase === "ready"`, else null. Implied by `update`. */
  pending_update_version: string | null;
  update: UpdateStatus;
  /** Drives `data-material`. Always "solid" on Linux and when the OS call failed. */
  material: WindowMaterial;
  /** Result of the last global-shortcut registration (startup or last config change). */
  shortcut_errors: ShortcutErrors;
}

/** What `update_config` did on the native side. The config is saved even if a shortcut failed. */
export interface ConfigApplied {
  material: WindowMaterial;
  shortcut_errors: ShortcutErrors;
}

export type ShareControlScope = "lightning_enforced" | "open_list_native";

/** Mirrors `lightning_proto::PairKind`: one of the user's own devices, or another person. */
export type PairKind = "device" | "person";

/** Mirrors `lightning_proto::ShareOrigin` (serde tag = "kind"). */
export type ShareOrigin =
  | { kind: "link" }
  /** Sent to one device or person; not a link to hand out. */
  | { kind: "direct_send"; peer_kind: PairKind; peer_id: string }
  /** Written by a newer version. */
  | { kind: "unknown" };

/** Mirrors `lightning_proto::RemoteCleanup`: a copy in cloud storage that still has to be deleted. */
export interface RemoteCleanup {
  /** `abandoned`: the storage is no longer configured (or is another account); retrying is pointless. */
  state: "pending" | "abandoned";
  attempts: number;
  /** `ErrorCode` string of the last failed attempt. */
  last_error?: string | null;
  next_attempt_at?: string | null;
}

/** Mirrors `lightning_proto::CloudShareState`. */
export interface CloudShareState {
  /** Fingerprint of the account that holds the copy (never the password). */
  origin?: string | null;
  /** The link carries a server-signed download address, so anyone with it can fetch. */
  public_link: boolean;
  /** Set from the moment the share stops until its remote copy is known to be gone. */
  cleanup?: RemoteCleanup | null;
}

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
    /** The shell replaces the password hash by this flag before a share reaches a webview. */
    has_password: boolean;
  };
  downloads: number;
  status: ShareStatus;
  share_uri: string;
  blob_hash: string | null;
  remote_path: string | null;
  encryption: ArchiveEncryption | null;
  created_at: string;
  /** Left out by Rust for a link (`{ kind: "link" }`). */
  origin?: ShareOrigin;
  /** The only node that may fetch it (direct sends). */
  audience_node_id?: string | null;
  /** Entries of the chosen folders that are not in the share (links, unreadable files); absent = 0. */
  skipped_entries?: number;
  /** The copy in cloud storage (sent as `openlist`), for shares archived there by this version or later. */
  openlist?: CloudShareState | null;
  /** The storage backend (`StorageBackendConfig.id`) a cloud archive was uploaded to. */
  storage_id?: string | null;
}

/** Mirrors `lightning_proto::TransferPeer`: who is on the other side, as this device knows them. */
export interface TransferPeer {
  kind: PairKind;
  /** The `TrustedDevice` or `Contact` id. */
  id: string;
  name: string;
}

/** Mirrors `lightning_proto::TransferPhase`. */
export type TransferPhase = "preparing" | "saving" | "unknown";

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
  /** English text of the failure, for details; not for matching. */
  error: string | null;
  /** Machine code of the failure (`lightning_core::ErrorCode`); absent unless the transfer failed. */
  error_code?: string | null;
  updated_at: string;
  /** Local file or top-level folder; absent while receiving and on old records. */
  local_path?: string | null;
  /** The device or person on the other side, when known. */
  peer?: TransferPeer | null;
  /** A phase of its own (hashing before a send, writing after a receive); absent while bytes move. */
  phase?: TransferPhase | null;
  /** A direct send's offer (`OutgoingOffer.offer_id` / `IncomingOffer.id`), when there is one. */
  offer_id?: string | null;
  /** Went through a proxy (relay or cloud storage); absent when not known. */
  via_proxy?: boolean | null;
}

/** Mirrors `lightning_proto::PeerInfo`: who someone says they are (sanitised by the core). */
export interface PeerInfo {
  name: string;
  platform: DevicePlatform;
}

/** Mirrors `lightning_proto::LinkKind`. */
export type LinkKind = "p2p" | "open_list";

/**
 * Mirrors `lightning_proto::LinkDescription` (`describe_link`): what a link is before anything
 * is downloaded. The sender is asked; no download is counted and no password is wanted.
 */
export interface LinkDescription {
  share_id: string;
  kind: LinkKind;
  /** Absent when the sender does not share who they are, for OpenList links, and `from_link_only`. */
  sender?: PeerInfo | null;
  /** The link is to a share of this device. */
  own: boolean;
  requires_password: boolean;
  /** Absent for a share with a password: the link alone reveals nothing about its files. */
  name?: string | null;
  total_bytes?: number | null;
  /** `u32` in Rust. */
  file_count?: number | null;
  expires_at?: string | null;
  /** The sender runs 0.1.0 and could not be asked: only what the link carries is known. */
  from_link_only: boolean;
}

/** URL of the OS-rendered preview for a file the app sent or received (`thumb` scheme). */
export function thumbnailSrc(path: string, sizePx: number): string {
  return `${convertFileSrc(path, "thumb")}?size=${sizePx}`;
}

/**
 * What text Lightning copies for the user is (`copy_text`'s `kind`, `lightning_core::CopyKind`).
 * Everything is `private` (never recorded, never synced) except a link to one of this device's
 * own shares, which also goes to the clipboards of the user's other desktops, never to a history.
 */
export type CopyKind = "private" | "own_share_link";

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
  /** It answered and no longer has this device as one of its own (removed there). Absent = false. */
  not_trusted_back?: boolean;
  /**
   * The last ping went over a direct path on the local network. Desktop clipboard sync
   * happens only then (never over relay, proxy or internet). Always false for phones. Absent = false.
   */
  on_lan?: boolean;
}

/** Live reachability of an accepted person (mirrors `lightning_proto::ContactPresence`). */
export interface ContactPresence {
  contact_id: string;
  online: boolean;
  channel: ChannelKind;
  rtt_ms: number | null;
  checked_at: string;
}

/** Mirrors `lightning_proto::ContactState`. */
export type ContactState = "suggested" | "accepted" | "blocked";
/** Mirrors `lightning_proto::ContactOrigin`. */
export type ContactOrigin = "received_from" | "sent_to" | "invite";

/** Mirrors `lightning_proto::Contact`: another person this device knows. */
export interface Contact {
  id: string;
  node_id: string;
  name: string;
  /** The name they last gave themselves, when it differs from what the user calls them. */
  asserted_name?: string | null;
  platform: DevicePlatform;
  state: ContactState;
  origin: ContactOrigin;
  auto_accept: boolean;
  created_at: string;
  last_transfer_at?: string | null;
  last_seen_at?: string | null;
}

/** Mirrors `lightning_proto::PairedPeer` (serde tag = "kind"). */
export type PairedPeer =
  | ({ kind: "device" } & TrustedDevice)
  | ({ kind: "person" } & Contact);

/** Mirrors `lightning_core::Invite`: an invite to show as a code and a QR. */
export interface Invite {
  id: string;
  kind: PairKind;
  uri: string;
  qr_svg: string;
  expires_at: string;
}

/** Mirrors `lightning_core::InviteDetails`: what a pasted invite says. */
export interface InviteDetails {
  kind: PairKind;
  node_id: string;
  name: string | null;
  platform: DevicePlatform;
  expires_at: string;
  /** Past its time by this device's clock. */
  expired: boolean;
  /** The inviter as already stored here. */
  known_as: PairedPeer | null;
}

/** Mirrors `lightning_proto::OfferSummary`. */
export interface OfferSummary {
  name: string;
  file_count: number;
  total_bytes: number;
  is_dir: boolean;
  /** Left out by Rust when empty. */
  top_names?: string[];
}

/** Mirrors `lightning_proto::OutgoingState`. */
export type OutgoingState =
  | "queued"
  | "waiting"
  | "accepted"
  | "failed"
  | "delivered"
  | "refused"
  | "cancelled"
  | "expired";

/** Mirrors `lightning_proto::OutgoingOffer`: one send to a device or person. */
export interface OutgoingOffer {
  id: string;
  share_id: string;
  peer_kind: PairKind;
  peer_id: string;
  node_id: string;
  peer_name: string;
  name: string;
  total_bytes: number;
  file_count: number;
  local_path?: string | null;
  state: OutgoingState;
  attempts: number;
  next_attempt_at?: string | null;
  /** `ErrorCode` string. */
  error_code?: string | null;
  created_at: string;
  updated_at: string;
  expires_at: string;
}

/** Mirrors `lightning_proto::IncomingState`. */
export type IncomingState =
  | "pending"
  | "accepted"
  | "ignored"
  | "cancelled"
  | "expired"
  | "completed"
  | "failed";

/**
 * Mirrors `lightning_proto::IncomingOffer`: a request someone made to this device. The shell
 * leaves out `ticket_uri` (the sender's link): a request is accepted by its id.
 */
export interface IncomingOffer {
  id: string;
  remote_offer_id?: string | null;
  node_id: string;
  peer_kind: PairKind;
  peer_id: string;
  shown_name: string;
  not_in_people: boolean;
  name_conflict: boolean;
  share_id: string;
  summary: OfferSummary;
  auto_accepted: boolean;
  state: IncomingState;
  ignored_at?: string | null;
  error_code?: string | null;
  local_path?: string | null;
  created_at: string;
  updated_at: string;
  expires_at: string;
}

/** Mirrors `lightning_core::BridgeStatus` (serde tag = "state"). */
export type BridgeStatus =
  | { state: "disabled" }
  /** Enabled, not listening: no phone is paired yet. Pairing one starts it. */
  | { state: "idle" }
  | {
      state: "running";
      port: number;
      tls_enabled: boolean;
      tls_fingerprint: string | null;
      web_page_enabled: boolean;
      tls_certificate_replaced: boolean;
    }
  | { state: "failed"; code: ErrorCode; message: string };

/** Mirrors `lightning_core::PhonePairing`: a one-time pairing code on screen. */
export interface PhonePairing {
  pairing_id: string;
  /** The phone this code re-links; null for a new phone. */
  device_id: string | null;
  expires_at: string;
  bridge_port: number;
  tls_enabled: boolean;
  tls_fingerprint: string | null;
  tls_certificate_sha256: string | null;
  desktop_id: string;
  local_host_hint: string;
  pair_links: PairLink[];
}

/** Mirrors `lightning_core::PhonePairingOutcome` (serde tag = "state"). */
export type PhonePairingOutcome =
  | { state: "paired"; device: TrustedDevice; relinked: boolean; from: string }
  | { state: "expired" }
  | { state: "cancelled" }
  | { state: "replaced" };

/** Mirrors `lightning_core::ShortcutCredentials`: for an iOS Shortcut, shown once. */
export interface ShortcutCredentials {
  device: TrustedDevice;
  bearer_token: string;
  device_key_hex: string;
  bridge_port: number;
  tls_enabled: boolean;
  tls_fingerprint: string | null;
  tls_certificate_sha256: string | null;
  desktop_id: string;
  local_host_hint: string;
  addresses: string[];
  /** What the pre-made Shortcuts scan on their first run (JSON with the token). A secret. */
  setup_code: string;
  /** QR code of `setup_code`, as an SVG document. */
  setup_qr_svg: string;
}

/** Mirrors `lightning_core::IosShortcutKind`. */
export type IosShortcutKind = "send_clipboard" | "pull_clipboard" | "send_files";

/** Mirrors `lightning_core::IosShortcutOffer`: one pre-made Shortcut the guide can add. */
export interface IosShortcutOffer {
  kind: IosShortcutKind;
  /** `icloud`: the owner's iCloud link; `desktop`: a one-time download from this computer. */
  source: "icloud" | "desktop";
  url: string;
  qr_svg: string;
}

/** Mirrors `lightning_core::IosSetup`: the iPhone setup guide on screen. */
export interface IosSetup {
  setup_id: string;
  /** When the download QR codes stop working. */
  links_expire_at: string;
  /** SHA-256 of the root certificate the profile installs, colon hex. */
  ca_fingerprint: string;
  /** Its first four bytes, which the profile's name carries. */
  ca_fingerprint_short: string;
  /** The profile download, one link per address, most likely first. */
  profile_links: PairLink[];
  /** What the Home Screen icon opens: `https://<label>.local:<port>/`. */
  web_clip_url: string;
  local_host_hint: string;
  /** The Shortcuts that can be added; a kind missing here is not available in this build. */
  shortcuts: IosShortcutOffer[];
}

/** Mirrors `lightning_core::StorageCheck`: what `testStorage` found. */
export interface StorageCheck {
  /** The account can get server-signed download links. */
  public_links: boolean;
  /** The password travels unencrypted. */
  cleartext_http: boolean;
}

/** Mirrors `lightning_core::AppEvent` (serde tag = "event"), sent as `lightning://event`. */
export type AppEvent =
  | ({ event: "transfer_progress" } & TransferProgressEvent)
  | ({ event: "share_updated" } & ShareRecord)
  /** Every new history entry, whether copied here or received from a device. */
  | ({ event: "clipboard_received" } & ClipboardItem)
  /** Sent when a receive ended up on a slow relay. */
  | {
      event: "channel_advice";
      task_id: string;
      channel: ChannelKind;
      rtt_ms: number | null;
      suggest_openlist: boolean;
    }
  /** Declared by the core but not emitted: the updater reports through `onUpdateStatus`. */
  | { event: "update_ready"; version: string }
  | { event: "device_presence"; devices: DevicePresence[] }
  /** The whole list after each round; empty while this device hides its presence. */
  | { event: "contact_presence"; contacts: ContactPresence[] }
  | { event: "network_status"; status: NetworkStatus }
  | { event: "outbox_updated"; items: OutboxItem[] }
  | { event: "contacts_updated"; contacts: Contact[] }
  | { event: "invite_accepted"; invite_id: string; peer: PairedPeer }
  | { event: "offers_updated"; incoming: IncomingOffer[]; outgoing: OutgoingOffer[] }
  | { event: "bridge_status"; status: BridgeStatus }
  | { event: "phone_pairing"; pairing_id: string; outcome: PhonePairingOutcome }
  /** A phone used fresh Shortcut credentials for the first time. */
  | { event: "phone_first_seen"; device_id: string }
  /** The LAN root certificate changed while running (a rename) after an iPhone profile went
   *  out: the same as the `ios_profile_outdated` startup notice. */
  | { event: "ios_profile_outdated" };

export type WindowLabel = "main" | "quick-popup" | "quick-send";

/** The pages `lightning://navigate` can name. */
export type NavigatePage = "send" | "activity" | "clipboard" | "devices" | "settings";

/** `lightning://navigate`: a notification was clicked and `label` should show `page`. */
export interface NavigateRequest {
  label: WindowLabel;
  /** Absent: stay on the page that is showing (a request, which shows on every page). */
  page?: NavigatePage | null;
  /** The transfers the notification was about. */
  transfer_ids: string[];
  /** The request (`IncomingOffer.id`) the notification was about (design-w2 D-5): brought into
   *  the request bar and focused, or highlighted on Activity. Absent from older shells. */
  offer_id?: string | null;
}

/** What `open_transfer` did: opened with the default app, or (for a type that is not opened on
 *  a click, such as a program) selected in the file manager. */
export type OpenOutcome = "opened" | "revealed";

/**
 * Mirrors `lightning_core::StartupNotice` (serde tag = "kind"): something that was wrong at
 * startup and was worked around instead of stopping the app.
 */
export type StartupNotice =
  | {
      kind: "config_recovered";
      /** The damaged file, kept for recovering values by hand. */
      backup_path: string | null;
      /** Settings that are back at their defaults, as dotted keys (`bridge.port`). */
      reset_keys: string[];
      /** Nothing could be read: every setting is at its default. */
      full_reset: boolean;
    }
  | { kind: "relay_url_ignored" }
  /** The blob store could not be opened and was replaced; `backup_path` is the old one. */
  | { kind: "blob_store_reset"; backup_path: string }
  /** The identity file was damaged: this device has a new identity. */
  | { kind: "identity_reset"; backup_path: string }
  /** The state database was damaged: history, shares and paired devices are gone. */
  | { kind: "state_db_recovered"; backup_path: string }
  /** The LAN root certificate changed after an iPhone setup profile went out: reinstall it. */
  | { kind: "ios_profile_outdated" };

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
