// Devices & People without React: ordering, names, initials, Device IDs, status lines and the
// state of a send to someone. Pure, so `people.test.mjs` runs it under plain Node.
import { fmt, type Dictionary } from "./i18n/index.ts";
import type {
  Contact,
  ContactPresence,
  DevicePlatform,
  DevicePresence,
  OutgoingOffer,
  TransferProgressEvent,
  TrustedDevice,
} from "./tauri/types.ts";

/* ---------- Names ---------- */

const CJK = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u;
const LATIN_START = /^\p{Script=Latin}/u;

function graphemes(text: string): string[] {
  if (typeof Intl !== "undefined" && "Segmenter" in Intl) {
    const segmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" });
    return [...segmenter.segment(text)].map((s) => s.segment);
  }
  return [...text];
}

/**
 * The letters of a monogram: for a Latin name the first letters of its first two words, in
 * capitals ("Ben Wu" -> "BW"); for a Chinese, Japanese or Korean name its first character
 * ("陈晓" -> "陈"); otherwise the first grapheme (an emoji, a digit).
 */
/**
 * A peer that gave no name: the core calls it "Unnamed" and the start of its key
 * (`contacts::unnamed`). Its initials would be made up ("UA"); the avatar shows a person.
 */
export function isUnnamed(name: string): boolean {
  return /^Unnamed [0-9a-z]{8}$/.test(name.trim());
}

export function initials(name: string): string {
  const words = name
    .trim()
    .split(/[\s\-_.·]+/u)
    .filter(Boolean);
  if (words.length === 0) return "?";
  const first = graphemes(words[0])[0] ?? "?";
  if (CJK.test(first)) return first;
  if (LATIN_START.test(first)) {
    const second = words[1] ? graphemes(words[1])[0] : undefined;
    const letters = second && LATIN_START.test(second) ? first + second : first;
    return letters.toLocaleUpperCase();
  }
  return first;
}

/** Thin space: groups of a Device ID are apart, yet copy and select as one value. */
const THIN = " ";

/**
 * A Device ID as people compare it: the first 16 hex characters, in four groups of four (the
 * one format everywhere; `groups` shortens it where only a hint fits, as in the request bar).
 */
export function groupedDeviceId(nodeId: string, groups = 4): string {
  const hex = nodeId
    .toLowerCase()
    .replace(/[^0-9a-z]/g, "")
    .slice(0, groups * 4);
  return hex.match(/.{1,4}/g)?.join(THIN) ?? "";
}

/** Lower case without accents, for matching what someone types against a name. */
export function fold(text: string): string {
  return text.normalize("NFKD").replace(/\p{M}/gu, "").toLocaleLowerCase();
}

/** Whether any of `names` contains the query `q` (case- and accent-insensitive). */
export function matchesQuery(q: string, ...names: (string | null | undefined)[]): boolean {
  const needle = fold(q.trim());
  if (!needle) return true;
  return names.some((name) => !!name && fold(name).includes(needle));
}

/** One row of the list, as far as telling names apart goes. */
export interface Named {
  id: string;
  name: string;
  platform: DevicePlatform;
  /** Node id, when there is one (phones have none). */
  nodeId?: string | null;
}

/**
 * What each row is called when two rows share a name: the platform is added ("Anna ·
 * Windows"), and when that is still not enough, the start of the Device ID ("Anna · a1b2").
 * Rows with a name of their own keep it as it is.
 */
export function distinctNames(
  rows: Named[],
  platformLabel: (platform: DevicePlatform) => string,
): Map<string, string> {
  const byName = new Map<string, Named[]>();
  for (const row of rows) {
    const key = fold(row.name);
    byName.set(key, [...(byName.get(key) ?? []), row]);
  }
  const out = new Map<string, string>();
  for (const group of byName.values()) {
    if (group.length === 1) {
      out.set(group[0].id, group[0].name);
      continue;
    }
    const platforms = new Map<DevicePlatform, number>();
    for (const row of group) platforms.set(row.platform, (platforms.get(row.platform) ?? 0) + 1);
    for (const row of group) {
      const unique = platforms.get(row.platform) === 1;
      const suffix =
        unique || !row.nodeId
          ? platformLabel(row.platform)
          : groupedDeviceId(row.nodeId).slice(0, 4);
      out.set(row.id, `${row.name} · ${suffix}`);
    }
  }
  return out;
}

/* ---------- Order ---------- */

const byName = (a: { name: string }, b: { name: string }) =>
  a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true });
const time = (iso: string | null | undefined) => (iso ? Date.parse(iso) || 0 : 0);

/** My Devices: online first, then by name. */
export function sortDevices(
  devices: TrustedDevice[],
  presence: Record<string, DevicePresence | undefined>,
): TrustedDevice[] {
  return [...devices].sort(
    (a, b) => Number(!!presence[b.id]?.online) - Number(!!presence[a.id]?.online) || byName(a, b),
  );
}

/** People: online first, then the most recent transfer, then by name. */
export function sortPeople(
  contacts: Contact[],
  presence: Record<string, ContactPresence | undefined>,
): Contact[] {
  return [...contacts].sort(
    (a, b) =>
      Number(!!presence[b.id]?.online) - Number(!!presence[a.id]?.online) ||
      time(b.last_transfer_at) - time(a.last_transfer_at) ||
      byName(a, b),
  );
}

/** Suggestions: the most recent transfer first (then the newest suggestion). */
export function sortSuggested(contacts: Contact[]): Contact[] {
  return [...contacts].sort(
    (a, b) =>
      time(b.last_transfer_at) - time(a.last_transfer_at) ||
      time(b.created_at) - time(a.created_at) ||
      byName(a, b),
  );
}

/** How many suggestions the list shows before "Show All". */
export const SUGGESTED_SHOWN = 20;

/** The People list split by state, each part in its order. */
export function peopleSections(
  contacts: Contact[],
  presence: Record<string, ContactPresence | undefined>,
): { people: Contact[]; suggested: Contact[]; blocked: Contact[] } {
  return {
    people: sortPeople(
      contacts.filter((c) => c.state === "accepted"),
      presence,
    ),
    suggested: sortSuggested(contacts.filter((c) => c.state === "suggested")),
    blocked: contacts.filter((c) => c.state === "blocked").sort(byName),
  };
}

/**
 * Who to offer as send targets (Transfer page tiles, Quick Send): accepted People with the most
 * recent transfer first, then whoever is online, then by name. Suggestions join only while
 * there are fewer than 4 People. Blocked people never.
 */
export function recentTargets(
  contacts: Contact[],
  presence: Record<string, ContactPresence | undefined>,
): Contact[] {
  const people = contacts
    .filter((c) => c.state === "accepted")
    .sort(
      (a, b) =>
        time(b.last_transfer_at) - time(a.last_transfer_at) ||
        Number(!!presence[b.id]?.online) - Number(!!presence[a.id]?.online) ||
        byName(a, b),
    );
  if (people.length >= 4) return people;
  return [...people, ...sortSuggested(contacts.filter((c) => c.state === "suggested"))];
}

export function personById(
  contacts: Contact[],
  id: string | null | undefined,
): Contact | undefined {
  return id ? contacts.find((c) => c.id === id) : undefined;
}

/**
 * Type-ahead in a list: the first label after `from` (wrapping) that starts with `prefix`,
 * case- and accent-insensitive; -1 when none does.
 */
export function typeAhead(labels: string[], from: number, prefix: string): number {
  const needle = fold(prefix);
  if (!needle || labels.length === 0) return -1;
  for (let step = 0; step < labels.length; step++) {
    const i = (from + step) % labels.length;
    if (fold(labels[i]).startsWith(needle)) return i;
  }
  return -1;
}

/** After a row goes away, the row to select: the next one, else the previous one. */
export function neighbourAfterRemoval(order: string[], removed: string): string | null {
  const i = order.indexOf(removed);
  if (i < 0) return order[0] ?? null;
  return order[i + 1] ?? order[i - 1] ?? null;
}

/* ---------- Sends to someone ---------- */

/** How long a tile keeps showing a result ("Delivered", "Not accepted"). */
export const RESULT_SHOWN_MS = 10_000;
/** How long a finished send stays listed under its person. */
export const FINISHED_LISTED_MS = 10 * 60_000;

const LIVE: ReadonlySet<OutgoingOffer["state"]> = new Set([
  "queued",
  "waiting",
  "accepted",
  "failed",
]);

/** Whether a send can still go somewhere (it can be cancelled). */
export const isLiveOffer = (offer: OutgoingOffer) => LIVE.has(offer.state);

/**
 * The send a tile or a row reports for one person or device: the newest one still under way,
 * else one that was delivered or refused in the last 10 s. Cancelled and expired sends are
 * never reported here.
 */
export function liveSendFor(
  outgoing: OutgoingOffer[],
  peerKind: "device" | "person",
  peerId: string,
  now: number,
): OutgoingOffer | undefined {
  const mine = outgoing
    .filter((o) => o.peer_kind === peerKind && o.peer_id === peerId)
    .sort((a, b) => time(b.created_at) - time(a.created_at));
  return (
    mine.find(isLiveOffer) ??
    mine.find(
      (o) =>
        (o.state === "delivered" || o.state === "refused") &&
        now - time(o.updated_at) < RESULT_SHOWN_MS,
    )
  );
}

/** Sends to one person or device that are under way or ended in the last 10 minutes. */
export function sendsFor(
  outgoing: OutgoingOffer[],
  peerKind: "device" | "person",
  peerId: string,
  now: number,
): OutgoingOffer[] {
  return outgoing
    .filter(
      (o) =>
        o.peer_kind === peerKind &&
        o.peer_id === peerId &&
        o.state !== "cancelled" &&
        (isLiveOffer(o) || now - time(o.updated_at) < FINISHED_LISTED_MS),
    )
    .sort((a, b) => time(b.created_at) - time(a.created_at));
}

/** When a reported result stops being reported (to re-render then); null if never. */
export function resultEndsAt(offer: OutgoingOffer | undefined): number | null {
  if (!offer || isLiveOffer(offer)) return null;
  return time(offer.updated_at) + RESULT_SHOWN_MS;
}

/** The transfer row of a send: by its offer id, else the newest send to the same peer. */
export function transferOfOffer(
  offer: OutgoingOffer,
  transfers: readonly TransferProgressEvent[],
): TransferProgressEvent | undefined {
  const sends = transfers.filter((t) => t.direction === "send");
  return (
    sends.find((t) => t.offer_id === offer.id) ??
    sends
      .filter(
        (t) =>
          !t.offer_id &&
          t.peer?.id === offer.peer_id &&
          time(t.updated_at) >= time(offer.created_at),
      )
      .sort((a, b) => time(b.updated_at) - time(a.updated_at))[0]
  );
}

/** A send being prepared (hashed) before there is an offer, for one peer. */
export function preparingFor(
  transfers: readonly TransferProgressEvent[],
  peerId: string,
): TransferProgressEvent | undefined {
  return transfers.find(
    (t) =>
      t.direction === "send" &&
      t.phase === "preparing" &&
      t.peer?.id === peerId &&
      (t.state === "queued" || t.state === "connecting" || t.state === "transferring"),
  );
}

/** Percent done of a transfer, or null before any byte is counted. */
export function percentDone(t: TransferProgressEvent | undefined): number | null {
  if (!t || t.total_bytes <= 0 || t.bytes_done <= 0) return null;
  return Math.min(100, Math.floor((t.bytes_done / t.total_bytes) * 100));
}

export type SendStatus =
  | { kind: "preparing"; percent: number | null }
  | { kind: "queued" }
  | { kind: "waiting" }
  | { kind: "connecting" }
  | { kind: "transferring"; percent: number }
  | { kind: "delivered" }
  | { kind: "refused" }
  | { kind: "failed" };

/** What a send to someone is doing, from its offer and its transfer row (honest: no number
 *  before bytes are counted, "Delivered" only when the offer says so). */
export function sendStatus(
  offer: OutgoingOffer | undefined,
  transfers: readonly TransferProgressEvent[],
  preparing?: TransferProgressEvent,
): SendStatus | null {
  if (!offer) {
    return preparing ? { kind: "preparing", percent: percentDone(preparing) } : null;
  }
  switch (offer.state) {
    case "queued":
      return { kind: "queued" };
    case "waiting":
      return { kind: "waiting" };
    case "accepted": {
      const percent = percentDone(transferOfOffer(offer, transfers));
      return percent === null ? { kind: "connecting" } : { kind: "transferring", percent };
    }
    case "delivered":
      return { kind: "delivered" };
    case "refused":
      return { kind: "refused" };
    case "failed":
      return { kind: "failed" };
    default:
      return null;
  }
}

/** The status line of a row (People list, device list) for a send to them. */
export function sendLineText(t: Dictionary, status: SendStatus): string {
  switch (status.kind) {
    case "preparing":
      return status.percent === null
        ? t.peoplePreparing
        : fmt(t.peoplePreparingPercent, { n: status.percent });
    case "queued":
      return t.peopleWhenOnline;
    case "waiting":
      return t.peopleWaiting;
    case "connecting":
      return t.peopleConnecting;
    case "transferring":
      // A bare "41%" says nothing in a list of people: what is at 41%.
      return fmt(t.peopleSendingPercent, { n: status.percent });
    case "delivered":
      return t.peopleDelivered;
    case "refused":
      return t.peopleNotAccepted;
    case "failed":
      return t.peopleTheirDownloadFailed;
  }
}

/* ---------- Status lines (section 2.8) ---------- */

export type Tone = "ok" | "off" | "danger" | "none";
export interface StatusLine {
  tone: Tone;
  text: string;
  /** Text is a result to stress ("Delivered" in green, "Not accepted" in red). */
  emphasis?: "ok" | "danger";
}

/**
 * The status of a person, first match wins: a send to them, then what their presence says,
 * then (presence unknown) when files last went either way or when they were added.
 */
export function personStatus(
  t: Dictionary,
  rel: (iso: string) => string,
  contact: Contact,
  presence: ContactPresence | undefined,
  send: SendStatus | null,
): StatusLine {
  if (contact.state === "blocked") return { tone: "none", text: t.peopleBlocked };
  if (send) {
    return {
      tone: "none",
      text: sendLineText(t, send),
      emphasis: send.kind === "delivered" ? "ok" : send.kind === "refused" ? "danger" : undefined,
    };
  }
  if (contact.state === "suggested") return { tone: "none", text: t.peopleSuggested };
  if (presence?.online) {
    return {
      tone: "ok",
      text:
        presence.channel === "lan_direct" ? `${t.deviceOnline} · ${t.channelLan}` : t.deviceOnline,
    };
  }
  if (presence) return { tone: "off", text: t.deviceOffline };
  if (contact.last_transfer_at) {
    const when = rel(contact.last_transfer_at);
    // The contact keeps one time for both directions; the origin says which way files went
    // when they first met, which is the best guess this release has.
    if (contact.origin === "sent_to")
      return { tone: "none", text: fmt(t.peopleSentAgo, { rel: when }) };
    if (contact.origin === "received_from") {
      return { tone: "none", text: fmt(t.peopleReceivedAgo, { rel: when }) };
    }
    return { tone: "none", text: fmt(t.peopleLastTransferAgo, { rel: when }) };
  }
  return { tone: "none", text: fmt(t.peopleAddedAgo, { rel: rel(contact.created_at) }) };
}

/**
 * The status of one of the user's devices: a send to it, then "removed on the other device",
 * then online (how it is reached) or offline (when it was last seen).
 */
export function deviceLine(
  t: Dictionary,
  rel: (iso: string) => string,
  device: TrustedDevice,
  presence: DevicePresence | undefined,
  send: SendStatus | null,
  channel: (kind: DevicePresence["channel"]) => string,
  /** A tile: just the route ("LAN"), the dot says online. */
  compact = false,
): StatusLine {
  if (send) {
    return {
      tone: "none",
      text: sendLineText(t, send),
      emphasis: send.kind === "delivered" ? "ok" : send.kind === "refused" ? "danger" : undefined,
    };
  }
  if (presence?.not_trusted_back) return { tone: "danger", text: t.peopleRemovedThere };
  // The dot alone does not say "online" to everyone: the words do, then the route.
  if (presence?.online) {
    const route = channel(presence.channel);
    return { tone: "ok", text: compact ? route : fmt(t.deviceOnlineVia, { route }) };
  }
  if (!presence) return { tone: "off", text: t.deviceChecking };
  return {
    tone: "off",
    text: device.last_seen_at
      ? fmt(t.deviceLastSeen, { t: rel(device.last_seen_at) })
      : t.deviceOffline,
  };
}

/**
 * Why the clipboard does or does not sync with a desktop right now. It syncs only over a
 * direct path on the same local network, never over a relay, a proxy or the internet.
 */
export function clipboardLanReason(
  t: Dictionary,
  name: string,
  presence: DevicePresence | undefined,
  channel: (kind: DevicePresence["channel"]) => string,
): string | null {
  if (!presence || presence.not_trusted_back) return null;
  if (!presence.online) return fmt(t.clipLanOffline, { name });
  if (presence.on_lan) return fmt(t.clipLanNow, { name });
  return fmt(t.clipLanNotNow, { name, route: channel(presence.channel) });
}

/* ---------- Invites ---------- */

/** "9:41": minutes and seconds left until `until`, never below zero. */
export function mmss(msLeft: number): string {
  const total = Math.max(0, Math.ceil(msLeft / 1000));
  const m = Math.floor(total / 60);
  const s = total % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}
