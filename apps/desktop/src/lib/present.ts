// How raw core data is put into words and icons. One place, so every page says the same thing.
import {
  File,
  FileArchive,
  FileAudio,
  FileCode,
  FileImage,
  FileText,
  FileVideo,
  Folder,
  Laptop,
  Monitor,
  Smartphone,
  type LucideIcon,
} from "lucide-react";
import type { ChannelKind, DevicePresence, ShareRecord, TrustedDevice } from "@/lib/tauri";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";

export function channelLabel(t: Dictionary, channel: ChannelKind): string {
  const map: Record<ChannelKind, string> = {
    lan_direct: t.channelLan,
    p2p_direct: t.channelDirect,
    relay: t.channelRelay,
    open_list: t.channelOpenList,
    lan_bridge: t.channelShortcuts,
    unknown: t.channelAuto,
  };
  return map[channel];
}

export function platformIcon(platform: TrustedDevice["platform"]): LucideIcon {
  if (platform === "ios" || platform === "android") return Smartphone;
  if (platform === "mac_os") return Laptop;
  return Monitor;
}

export function platformLabel(t: Dictionary, platform: TrustedDevice["platform"]): string {
  const map: Record<TrustedDevice["platform"], string> = {
    windows: t.platformWindows,
    mac_os: t.platformMac,
    ios: t.platformIos,
    android: t.platformAndroid,
    linux: t.platformLinux,
    unknown: t.platformUnknown,
  };
  return map[platform] ?? t.platformUnknown;
}

/** Name of the OS this app runs on, from the bootstrap state's `platform` ("macos", "windows", …). */
export function hostPlatformLabel(t: Dictionary, platform: string): string {
  if (platform === "macos") return t.platformMac;
  if (platform === "windows") return t.platformWindows;
  if (platform === "linux") return t.platformLinux;
  return t.platformUnknown;
}

/** Desktops run a P2P node, so files can be pushed to them directly. */
export const canPushTo = (device: TrustedDevice) => !!device.iroh_node_id;

/**
 * Phones reach us over the LAN bridge (browser page or Shortcuts) and have no P2P node. Sending
 * to one queues the files; the phone downloads them when the user taps Download.
 */
export const isPhone = (device: TrustedDevice) => !device.iroh_node_id;

/**
 * Whether files can go to the device this moment: a phone always (its files wait in a queue),
 * a desktop only while it is online.
 */
export const canReceiveNow = (device: TrustedDevice, presence: DevicePresence | undefined) =>
  isPhone(device) || !!presence?.online;

/** Whether a share asks for a password. The hash itself is never shown or compared here. */
export const hasPassword = (share: ShareRecord) => share.policy.has_password === true;

/** Whether a share's expiry time has passed, even if the core has not swept it yet. */
export const isExpired = (share: ShareRecord, now = Date.now()) =>
  share.policy.expires_at !== null && Date.parse(share.policy.expires_at) <= now;

/**
 * "Show in Finder" / "Show in File Explorer": the file manager by its own name. `platform` is
 * the bootstrap state's ("macos", "windows", …), not the skin, which Linux shares with Windows.
 */
export function revealLabel(t: Dictionary, platform: string): string {
  if (platform === "macos") return t.revealMac;
  return platform === "windows" ? t.revealWindows : t.revealOther;
}

export type DeviceStatus = { tone: "ok" | "off"; text: string };

export function deviceStatus(
  t: Dictionary,
  locale: SupportedLocale,
  device: TrustedDevice,
  presence: DevicePresence | undefined,
): DeviceStatus {
  if (presence?.online) {
    return { tone: "ok", text: channelLabel(t, presence.channel) };
  }
  if (!presence) return { tone: "off", text: t.deviceChecking };
  // It answered, but no longer has this device as one of its own: nothing can be sent to it.
  if (presence.not_trusted_back) return { tone: "off", text: t.deviceNotTrustedBack };
  return {
    tone: "off",
    text: device.last_seen_at
      ? fmt(t.deviceLastSeen, { t: relativeTime(locale, device.last_seen_at) })
      : t.deviceOffline,
  };
}

/** "just now", "5 min ago", "yesterday", or a short date. */
export function relativeTime(locale: SupportedLocale, iso: string): string {
  const then = new Date(iso).getTime();
  const seconds = Math.round((then - Date.now()) / 1000);
  const rtf = new Intl.RelativeTimeFormat(locale, { numeric: "auto", style: "short" });
  const abs = Math.abs(seconds);
  if (abs < 45) return rtf.format(0, "second");
  if (abs < 3600) return rtf.format(Math.round(seconds / 60), "minute");
  if (abs < 86400) return rtf.format(Math.round(seconds / 3600), "hour");
  if (abs < 86400 * 7) return rtf.format(Math.round(seconds / 86400), "day");
  return new Date(iso).toLocaleDateString(locale, { month: "short", day: "numeric" });
}

const EXT_ICONS: [RegExp, LucideIcon][] = [
  [/\.(png|jpe?g|gif|heic|webp|svg|bmp|tiff?|fig|psd|sketch)$/i, FileImage],
  [/\.(mp4|mov|mkv|avi|webm|m4v)$/i, FileVideo],
  [/\.(mp3|m4a|wav|flac|aac|ogg)$/i, FileAudio],
  [/\.(zip|rar|7z|tar|gz|tgz|xz|dmg|iso)$/i, FileArchive],
  [/\.(txt|md|pdf|docx?|pages|rtf|xlsx?|csv|pptx?|key)$/i, FileText],
  [/\.(rs|ts|tsx|js|py|go|json|toml|ya?ml|sh|c|cpp|h|swift|kt)$/i, FileCode],
];

export function fileIcon(name: string, folder = false): LucideIcon {
  if (folder) return Folder;
  return EXT_ICONS.find(([re]) => re.test(name))?.[1] ?? File;
}
