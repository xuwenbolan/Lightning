// Hand-written mirror of the Rust serde types and the commands of `src-tauri/src/commands.rs`.
// Keep it exact: a field here is a field there, with the same name and optionality.
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type { AppError, ErrorCode } from "./errors.ts";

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
  /**
   * WRITE-ONLY. Always "" in everything Rust sends. In `update_config` / `test_openlist`, ""
   * keeps (uses) the stored password and anything else replaces it.
   */
  password: string;
  /** READ-ONLY: whether a password is stored. Ignored when sent back. */
  has_password: boolean;
  base_dir: string;
  public_base_url: string | null;
  proxy_url: string | null;
  /**
   * Accept an `http://` server that is not on this machine or the local network (the password
   * would cross the internet unencrypted). Rust leaves the key out while it is off.
   */
  allow_insecure_http?: boolean;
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
  network: {
    custom_relay_url: string | null;
    /** Find the user's other devices on the local network. */
    lan_discovery: boolean;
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
  privacy: {
    /** Send this device's name and platform to the devices it talks to. */
    share_identity: boolean;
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
  /** `openlist.has_password` after this save (kept, replaced or forgotten). */
  openlist_has_password: boolean;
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

/** Mirrors `lightning_proto::RemoteCleanup`: a copy on OpenList that still has to be deleted. */
export interface RemoteCleanup {
  /** `abandoned`: OpenList is no longer configured (or another account); retrying is pointless. */
  state: "pending" | "abandoned";
  attempts: number;
  /** `ErrorCode` string of the last failed attempt. */
  last_error?: string | null;
  next_attempt_at?: string | null;
}

/** Mirrors `lightning_proto::OpenListShareState`. */
export interface OpenListShareState {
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
  /** The copy on OpenList, for shares archived there by this version or later. */
  openlist?: OpenListShareState | null;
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

/** Mirrors `lightning_core::OpenListCheck`. */
export interface OpenListCheck {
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
  page: NavigatePage;
  /** The transfers the notification was about. */
  transfer_ids: string[];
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


export const isTauri = () => typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** Label of the window this webview lives in ("main" in the browser preview). */
export function currentWindowLabel(): WindowLabel {
  return isTauri() ? (getCurrentWindow().label as WindowLabel) : "main";
}

const mockState: AppBootstrapState = {
  node_id: "demo-node-ed25519-preview",
  bridge_port: 53318,
  app_version: "0.1.2",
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
    network: { custom_relay_url: null, lan_discovery: true },
    openlist: {
      endpoint_url: "",
      username: "",
      password: "",
      has_password: false,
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
    privacy: { share_identity: true },
    receive: { requests_from: "people_and_senders", auto_accept_max_bytes: 2 * 1024 ** 3 },
    notifications: { transfer_received: true },
  },
};

/** A command. In the browser preview there is no core to ask, and the caller is told so. */
function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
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
async function callOptional<T>(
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

function on<T>(event: string, cb: (payload: T) => void): Promise<UnlistenFn> {
  if (!isTauri()) return Promise.resolve(() => {});
  return listen<T>(event, (e) => cb(e.payload));
}

export const api = {
  async getAppState(): Promise<AppBootstrapState> {
    if (!isTauri()) return structuredClone(mockState);
    return invoke<AppBootstrapState>("get_app_state");
  },
  /** Always send the whole config: a field left out silently takes its default in Rust. */
  async updateConfig(config: AppConfig): Promise<ConfigApplied> {
    if (!isTauri()) {
      const has_password = config.openlist.password !== "" || mockState.config.openlist.has_password;
      mockState.config = { ...config, openlist: { ...config.openlist, password: "", has_password } };
      return {
        material: mockState.material,
        shortcut_errors: mockState.shortcut_errors,
        openlist_has_password: has_password,
      };
    }
    return invoke<ConfigApplied>("update_config", { config });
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
  async completeOnboarding(payload: {
    device_name: string;
    locale: LocaleSetting;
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
  createShare(req: {
    paths: string[];
    mode: ShareMode;
    encryption?: ArchiveEncryption;
    password?: string;
    /** `i64` in Rust: a whole number of hours. */
    ttl_hours?: number;
    /** `u32` in Rust: a whole number from 1 up (see `parseDownloadLimit`). */
    max_downloads?: number;
    burn_after_read: boolean;
  }): Promise<ShareRecord> {
    return call<ShareRecord>("create_share", { req });
  },
  /** Download a share into the download folder; resolves with the saved paths when it is done. */
  receiveTicket(ticket: string, password?: string): Promise<string[]> {
    return call<string[]>("receive_ticket", { ticket, password: password || null });
  },
  /** What a pasted link is (name, size, sender), asked of the sender; counts no download. */
  describeLink(ticket: string): Promise<LinkDescription> {
    return call<LinkDescription>("describe_link", { ticket });
  },
  revokeShare(share_id: string): Promise<boolean> {
    return call<boolean>("revoke_share", { shareId: share_id });
  },
  /**
   * Remove an ended share's record (the files stay). Refused while it is active or still being
   * downloaded (`share_active`) and while its OpenList copy is being deleted.
   */
  deleteShareRecord(shareId: string): Promise<boolean> {
    return call<boolean>("delete_share_record", { shareId });
  },
  /** Remove every ended share record that can go; answers the removed share ids. */
  clearEndedShares(): Promise<string[]> {
    return call<string[]>("clear_ended_shares");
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
  /** Put text on the system clipboard and into the history; null when it is already the latest. */
  pushLocalClipboard(text: string): Promise<ClipboardItem | null> {
    return call<ClipboardItem | null>("push_local_clipboard", { text });
  },
  setClipboardPinned(id: string, pinned: boolean): Promise<boolean> {
    return call<boolean>("set_clipboard_pinned", { id, pinned });
  },
  deleteClipboard(id: string): Promise<boolean> {
    return call<boolean>("delete_clipboard", { id });
  },
  /** Delete every history entry that is not pinned; answers the deleted ids. */
  clearClipboardHistory(): Promise<string[]> {
    return call<string[]>("clear_clipboard_history");
  },
  queueForPhone(deviceId: string, paths: string[]): Promise<OutboxItem[]> {
    return call<OutboxItem[]>("queue_for_phone", { deviceId, paths });
  },
  async listOutbox(): Promise<OutboxItem[]> {
    if (!isTauri()) return [];
    return invoke<OutboxItem[]>("list_outbox");
  },
  removeOutboxItem(id: string): Promise<boolean> {
    return call<boolean>("remove_outbox_item", { id });
  },
  async listDevices(): Promise<TrustedDevice[]> {
    if (!isTauri()) return [];
    return invoke<TrustedDevice[]>("list_devices");
  },
  removeDevice(id: string): Promise<boolean> {
    return call<boolean>("remove_device", { id });
  },
  /** Change a device's options; resolves with the device as stored. */
  updateDeviceOptions(
    id: string,
    autoAcceptFiles: boolean,
    syncClipboard: boolean,
  ): Promise<TrustedDevice> {
    return call<TrustedDevice>("update_device_options", { id, autoAcceptFiles, syncClipboard });
  },
  /** Send to one of the user's desktops; `offers_updated` events follow the send from there. */
  sendToDevice(deviceId: string, paths: string[]): Promise<OutgoingOffer> {
    return call<OutgoingOffer>("send_to_device", { deviceId, paths });
  },
  /** Send to a person: they get a request. */
  sendToContact(contactId: string, paths: string[]): Promise<OutgoingOffer> {
    return call<OutgoingOffer>("send_to_contact", { contactId, paths });
  },
  async listDevicePresence(): Promise<DevicePresence[]> {
    if (!isTauri()) return [];
    return invoke<DevicePresence[]>("list_device_presence");
  },
  /** Ping every desktop now (up to 5 s for one that is unreachable) and report. */
  async refreshDevicePresence(): Promise<DevicePresence[]> {
    if (!isTauri()) return [];
    return invoke<DevicePresence[]>("refresh_device_presence");
  },
  testOpenList(config: OpenListConfig): Promise<void> {
    return call("test_openlist", { config });
  },
  /** Like `testOpenList`, and says what the account allows. */
  checkOpenList(config: OpenListConfig): Promise<OpenListCheck> {
    return call<OpenListCheck>("check_openlist", { config });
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
  /**
   * Select a transfer's file in Finder / Explorer. Rust looks the path up by id; it rejects
   * when the record has no `local_path` or the file is gone (moved or deleted).
   */
  revealTransfer(taskId: string): Promise<void> {
    return call<void>("reveal_transfer", { taskId });
  },
  /** Open a transfer's file with its default app, or reveal it when that is not safe. */
  openTransfer(taskId: string): Promise<OpenOutcome> {
    return call<OpenOutcome>("open_transfer", { taskId });
  },
  /** Select the files a share was created from. */
  revealShare(shareId: string): Promise<void> {
    return call<void>("reveal_share", { shareId });
  },

  /** Stop a running transfer; false when none runs under that id any more. */
  cancelTransfer(taskId: string): Promise<boolean> {
    return call<boolean>("cancel_transfer", { taskId });
  },
  /** Remove an ended transfer's record (the file stays). Refused while it runs. */
  deleteTransfer(taskId: string): Promise<boolean> {
    return call<boolean>("delete_transfer", { taskId });
  },
  /** Remove every ended transfer's record (files stay); answers the removed task ids. */
  clearFinishedTransfers(): Promise<string[]> {
    return call<string[]>("clear_finished_transfers");
  },
  /** Whether `path` is an existing folder (where the Open dialog may start). */
  isFolder(path: string): Promise<boolean> {
    return call<boolean>("is_folder", { path });
  },

  // Invites: adding a device (or, later, a person).
  /** One use, ten minutes, while this app runs. */
  createInvite(kind: PairKind): Promise<Invite> {
    return call<Invite>("create_invite", { kind });
  },
  cancelInvite(id: string): Promise<boolean> {
    return call<boolean>("cancel_invite", { id });
  },
  inspectInvite(uri: string): Promise<InviteDetails> {
    return call<InviteDetails>("inspect_invite", { uri });
  },
  /** Ask the inviter (whose app must be running) and store them here on its yes. */
  acceptInvite(uri: string): Promise<PairedPeer> {
    return call<PairedPeer>("accept_invite", { uri });
  },

  // People.
  async listContacts(): Promise<Contact[]> {
    if (!isTauri()) return [];
    return invoke<Contact[]>("list_contacts");
  },
  addContact(id: string): Promise<Contact> {
    return call<Contact>("add_contact", { id });
  },
  renameContact(id: string, name: string): Promise<Contact> {
    return call<Contact>("rename_contact", { id, name });
  },
  setContactAutoAccept(id: string, autoAccept: boolean): Promise<Contact> {
    return call<Contact>("set_contact_auto_accept", { id, autoAccept });
  },
  blockContact(id: string): Promise<Contact> {
    return call<Contact>("block_contact", { id });
  },
  removeContact(id: string): Promise<boolean> {
    return call<boolean>("remove_contact", { id });
  },

  // Direct sends and requests.
  async listOutgoingOffers(): Promise<OutgoingOffer[]> {
    if (!isTauri()) return [];
    return invoke<OutgoingOffer[]>("list_outgoing_offers");
  },
  async listIncomingOffers(): Promise<IncomingOffer[]> {
    if (!isTauri()) return [];
    return invoke<IncomingOffer[]>("list_incoming_offers");
  },
  cancelOffer(id: string): Promise<OutgoingOffer> {
    return call<OutgoingOffer>("cancel_offer", { id });
  },
  /** Turn a send that is not getting through into a link. */
  copyLinkInstead(id: string): Promise<ShareRecord> {
    return call<ShareRecord>("copy_link_instead", { id });
  },
  /** Download a request into the download folder (in the background). */
  acceptOffer(id: string): Promise<IncomingOffer> {
    return call<IncomingOffer>("accept_offer", { id });
  },
  ignoreOffer(id: string): Promise<IncomingOffer> {
    return call<IncomingOffer>("ignore_offer", { id });
  },
  blockOfferSender(id: string): Promise<Contact> {
    return call<Contact>("block_offer_sender", { id });
  },

  // The LAN bridge and phones.
  async getBridgeStatus(): Promise<BridgeStatus> {
    if (!isTauri()) return { state: "idle" };
    return invoke<BridgeStatus>("get_bridge_status");
  },
  restartBridge(): Promise<BridgeStatus> {
    return call<BridgeStatus>("restart_bridge");
  },
  /** A one-time code for a new phone; `phone_pairing` says how it ended. Blank name = the phone's. */
  startPhonePairing(name: string, platform: "ios" | "android"): Promise<PhonePairing> {
    return call<PhonePairing>("start_phone_pairing", { name, platform });
  },
  /** A new code for a paired phone whose page no longer reaches this desktop. */
  relinkPhone(deviceId: string): Promise<PhonePairing> {
    return call<PhonePairing>("relink_phone", { deviceId });
  },
  cancelPhonePairing(pairingId: string): Promise<boolean> {
    return call<boolean>("cancel_phone_pairing", { pairingId });
  },
  /** Credentials for an iOS Shortcut, shown once; the phone exists from now on. */
  createShortcutCredentials(name: string): Promise<ShortcutCredentials> {
    return call<ShortcutCredentials>("create_shortcut_credentials", { name });
  },
  /** Open the iPhone setup guide; it keeps the LAN service listening until closed. */
  startIosSetup(): Promise<IosSetup> {
    return call<IosSetup>("start_ios_setup");
  },
  cancelIosSetup(setupId: string): Promise<boolean> {
    return call<boolean>("cancel_ios_setup", { setupId });
  },
  /** Links to the phone page without any secret ("open on phone"). */
  phonePageLinks(): Promise<PairLink[]> {
    return call<PairLink[]>("phone_page_links");
  },
  /** Remove every queued phone file that was downloaded; resolves with how many. */
  clearDownloadedOutbox(): Promise<number> {
    return call<number>("clear_downloaded_outbox");
  },

  /**
   * Write text to the system clipboard from Rust, where no focus or user gesture is needed.
   * `ABSENT` in the browser preview, where the caller falls back to the web APIs.
   */
  copyText(text: string): Promise<void | typeof ABSENT> {
    return callOptional<void>("copy_text", { text });
  },
  async getStartupNotices(): Promise<StartupNotice[]> {
    if (!isTauri()) return [];
    return invoke<StartupNotice[]>("get_startup_notices");
  },

  onCoreEvent(cb: (payload: AppEvent) => void): Promise<UnlistenFn> {
    return on<AppEvent>("lightning://event", cb);
  },
  /**
   * Wake-up signal: paths are waiting. The payload is the queue at that moment, but events sent
   * before the webview listened are lost, so collect with `takeQuickSendPaths` instead.
   */
  onQuickSendPaths(cb: (queue: string[]) => void): Promise<UnlistenFn> {
    return on<string[]>("lightning://quick-send-paths", cb);
  },
  /**
   * The saved config or the native state derived from it changed; refetch `getAppState`. The
   * payload is null: the config holds the OpenList password and is not broadcast.
   */
  onConfigChanged(cb: (payload: null) => void): Promise<UnlistenFn> {
    return on<null>("lightning://config-changed", cb);
  },
  /** `skipped` core events were dropped; refetch everything they normally keep fresh. */
  onResync(cb: (payload: { skipped: number }) => void): Promise<UnlistenFn> {
    return on<{ skipped: number }>("lightning://resync", cb);
  },
  /** Rust showed and focused a window. Arrives in every window: compare the label. */
  onWindowShown(cb: (label: WindowLabel) => void): Promise<UnlistenFn> {
    return on<{ label: WindowLabel }>("lightning://window-shown", (p) => cb(p.label));
  },
  /** Rust hid a window. Arrives in every window: compare the label. */
  onWindowHidden(cb: (label: WindowLabel) => void): Promise<UnlistenFn> {
    return on<{ label: WindowLabel }>("lightning://window-hidden", (p) => cb(p.label));
  },
  /** The whole updater state, on every change (download progress about 4 times a second). */
  onUpdateStatus(cb: (status: UpdateStatus) => void): Promise<UnlistenFn> {
    return on<UpdateStatus>("lightning://update-status", cb);
  },
  /** A notification was clicked. Arrives in every window: compare the label. */
  onNavigate(cb: (request: NavigateRequest) => void): Promise<UnlistenFn> {
    return on<NavigateRequest>("lightning://navigate", cb);
  },
  /** The trusted devices changed (in any window, or a phone / desktop paired); refetch them. */
  onDevicesChanged(cb: (payload: null) => void): Promise<UnlistenFn> {
    return on<null>("lightning://devices-changed", cb);
  },
  /** Clipboard entries were pinned, unpinned or deleted (in any window); refetch the history. */
  onClipboardChanged(cb: (payload: null) => void): Promise<UnlistenFn> {
    return on<null>("lightning://clipboard-changed", cb);
  },
};
