// How a running transfer is put into words: the bar, the line under it, the speed and the
// time left (design-w2 0.4 and 5.2). Pure, so the thresholds and the rounding are tested.
//
// Honest numbers: the percentage is rounded down and never says 100 % before the transfer
// completed; no speed or time left before the first samples settle; while reconnecting the
// bar stays where it was and speed and time left are hidden.
import type { Dictionary } from "./i18n/index.ts";
import { fmt } from "./i18n/index.ts";
import type { TransferProgressEvent } from "./tauri/index.ts";
import { formatBytes } from "./utils.ts";

/** Speed is shown once the transfer has been moving this long (the first samples are noise). */
export const SPEED_AFTER_MS = 2000;
/** The time left is shown once the transfer has been moving this long… */
export const ETA_AFTER_MS = 3000;
/** …and only while there is at least this much of it (below, the bar says it). */
export const ETA_MIN_SECONDS = 5;
/** The time left is re-worded at most this often; the bar follows every event. */
export const ETA_REFRESH_MS = 1000;

type Transfer = Pick<
  TransferProgressEvent,
  | "direction"
  | "state"
  | "phase"
  | "bytes_done"
  | "total_bytes"
  | "speed_bps"
  | "channel"
  | "peer"
>;

/** `floor(done / total * 100)`, 0…99 until the transfer completed; null without a size. */
export function percent(tr: Pick<Transfer, "bytes_done" | "total_bytes" | "state">): number | null {
  if (tr.total_bytes <= 0) return null;
  if (tr.state === "completed") return 100;
  const value = Math.floor((Math.max(0, tr.bytes_done) / tr.total_bytes) * 100);
  return Math.min(99, Math.max(0, value));
}

/**
 * "About 15 s left" / "大约还剩 15 秒": under a minute in 5 s steps, under an hour in whole
 * minutes, then hours and minutes. Null when it would be under 5 s or cannot be known.
 */
export function formatEta(t: Dictionary, remainingBytes: number, speedBps: number): string | null {
  if (!(speedBps > 0) || !(remainingBytes > 0)) return null;
  const seconds = remainingBytes / speedBps;
  if (!Number.isFinite(seconds) || seconds < ETA_MIN_SECONDS) return null;
  if (seconds < 57.5) {
    return fmt(t.etaSeconds, { n: Math.max(5, Math.round(seconds / 5) * 5) });
  }
  const minutes = Math.max(1, Math.round(seconds / 60));
  if (minutes < 60) return fmt(t.etaMinutes, { n: minutes });
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest === 0 ? fmt(t.etaHours, { h: hours }) : fmt(t.etaHoursMinutes, { h: hours, m: rest });
}

/**
 * "12.3 of 29.1 MB" / "12.3 / 29.1 MB": the unit once when both sides share it, otherwise
 * on both ("900 KB of 1.2 MB").
 */
export function bytesOf(t: Dictionary, done: number, total: number): string {
  const a = formatBytes(Math.max(0, done));
  const b = formatBytes(total);
  const unit = (text: string) => text.slice(text.lastIndexOf(" ") + 1);
  const done1 = unit(a) === unit(b) ? a.slice(0, a.lastIndexOf(" ")) : a;
  return fmt(t.progressBytesOf, { done: done1, total: b });
}

/** "Receiving from Anna" / "Sending" (no peer known): the direction, with the peer when known. */
export function directionText(t: Dictionary, tr: Pick<Transfer, "direction" | "peer">): string {
  const name = tr.peer?.name;
  if (tr.direction === "send") {
    return name ? fmt(t.progressSendingTo, { name }) : t.directionSending;
  }
  return name ? fmt(t.progressReceivingFrom, { name }) : t.directionReceiving;
}

export interface ProgressView {
  /** Fraction 0…1 for a determinate bar; undefined for the indeterminate one. */
  value: number | undefined;
  /** The bar is drawn in the quiet colour (paused). */
  paused: boolean;
  /** The line under the bar (without the time left). */
  meta: string;
  /** "About 15 s left", shown after `meta`; re-worded at most once a second (`throttleText`). */
  eta: string | null;
  /** A third line, when something needs explaining (the connection dropped). */
  note: string | null;
  /** The work can no longer be stopped (it is putting the files in place). */
  committing: boolean;
  /** The bytes are moving and the route is worth showing. */
  moving: boolean;
}

/**
 * What a running row shows. `movingForMs` is how long the transfer has been in
 * `transferring` without a break (null: not moving), from [`TransferClock`].
 */
export function progressView(
  t: Dictionary,
  tr: Transfer,
  movingForMs: number | null,
): ProgressView {
  const pct = percent(tr);
  const fraction = pct === null ? undefined : Math.min(1, tr.bytes_done / tr.total_bytes);
  const view = (patch: Partial<ProgressView> & Pick<ProgressView, "meta">): ProgressView => ({
    value: undefined,
    paused: false,
    eta: null,
    note: null,
    committing: false,
    moving: false,
    ...patch,
  });

  if (tr.state === "queued") return view({ meta: t.progressQueued });
  if (tr.phase === "saving") return view({ meta: t.progressSaving, committing: true });
  if (tr.phase === "preparing") {
    return pct === null
      ? view({ meta: t.progressPreparing })
      : view({ value: fraction, meta: fmt(t.progressPreparingPct, { pct }) });
  }
  if (tr.state === "paused") {
    return view({ value: fraction, paused: true, meta: t.statePaused });
  }
  if (tr.state === "connecting") {
    if (tr.bytes_done > 0) {
      return view({
        value: fraction,
        meta: pct === null ? t.progressReconnecting : fmt(t.progressReconnectingPct, { pct }),
        note: t.progressReconnectNote,
      });
    }
    return view({ meta: t.progressConnecting });
  }

  // Transferring.
  const dir = directionText(t, tr);
  const moving = movingForMs !== null;
  const showSpeed = moving && tr.speed_bps > 0 && movingForMs >= SPEED_AFTER_MS;
  const speed = showSpeed ? `${formatBytes(tr.speed_bps)}/s` : null;
  if (pct === null) {
    const parts = [dir, tr.bytes_done > 0 ? formatBytes(tr.bytes_done) : null, speed];
    return view({ meta: parts.filter(Boolean).join(" · "), moving: true });
  }
  const eta =
    showSpeed && movingForMs >= ETA_AFTER_MS
      ? formatEta(t, tr.total_bytes - tr.bytes_done, tr.speed_bps)
      : null;
  const parts = [dir, `${pct}%`, bytesOf(t, tr.bytes_done, tr.total_bytes), speed];
  return view({ value: fraction, meta: parts.filter(Boolean).join(" · "), eta, moving: true });
}

/** Whether the bytes of `tr` are moving now (a phase of its own is not moving). */
const isMoving = (tr: Pick<Transfer, "state" | "phase">) =>
  tr.state === "transferring" && tr.phase !== "preparing" && tr.phase !== "saving";

/**
 * Since when each transfer has been moving without a break, by task id: the speed and time
 * left wait for the first samples to settle, again after every reconnect.
 */
export class TransferClock {
  private since = new Map<string, number>();

  /** How long `tr` has been moving, as of `now`; null when it is not moving. */
  observe(tr: Pick<TransferProgressEvent, "task_id" | "state" | "phase">, now: number): number | null {
    if (!isMoving(tr)) {
      this.since.delete(tr.task_id);
      return null;
    }
    let start = this.since.get(tr.task_id);
    if (start === undefined) {
      start = now;
      this.since.set(tr.task_id, now);
    }
    return now - start;
  }

  /** Forget the transfers that are not in `running` any more. */
  keepOnly(running: Iterable<string>): void {
    const keep = new Set(running);
    for (const id of this.since.keys()) if (!keep.has(id)) this.since.delete(id);
  }
}

/** A text that may change at most every `ms`, and when it was last changed. */
export interface Throttled {
  text: string;
  at: number;
}

/**
 * What to show of a text that changes with every event: the new value once `ms` passed since
 * the last change, else the one shown. Appearing and disappearing are immediate.
 */
export function throttleText(
  shown: Throttled | null,
  next: string | null,
  now: number,
  ms = ETA_REFRESH_MS,
): Throttled | null {
  if (next === null) return null;
  if (shown === null) return { text: next, at: now };
  if (shown.text === next || now - shown.at < ms) return shown;
  return { text: next, at: now };
}

/** "Cancelled at 42%" when it got somewhere, else "Cancelled". */
export function cancelledText(t: Dictionary, tr: Pick<Transfer, "bytes_done" | "total_bytes" | "state">): string {
  const pct = tr.total_bytes > 0 && tr.bytes_done > 0 ? percent(tr) : null;
  return pct === null ? t.stateCancelled : fmt(t.cancelledAt, { pct });
}

/** Which glyph a route chip leads with. */
export type RouteGlyph = "lan" | "direct" | "relay" | "cloud" | "phone";

export interface RouteInfo {
  glyph: RouteGlyph;
  /** "LAN", "Relay · Proxy". */
  label: string;
  /** For the row's accessible text: "via LAN". */
  spoken: string;
  /** The tooltip, with the round trip when known. */
  tooltip: string;
}

/**
 * The route chip of a transfer (design-w2 5.4): how its bytes travel. `viaProxy` adds
 * "· Proxy" to relay and cloud routes (the only ones a proxy can carry). None for `unknown`.
 */
export function routeInfo(
  t: Dictionary,
  channel: TransferProgressEvent["channel"],
  viaProxy: boolean | null | undefined,
  rttMs: number | null | undefined,
): RouteInfo | null {
  const proxy = viaProxy === true;
  const rtt = typeof rttMs === "number" && rttMs >= 0 ? Math.round(rttMs) : null;
  const withRtt = (tip: string) => (rtt === null ? tip : `${tip}${fmt(t.routeRtt, { ms: rtt })}`);
  const make = (glyph: RouteGlyph, label: string, tooltip: string): RouteInfo => ({
    glyph,
    label,
    spoken: fmt(t.routeVia, { route: label }),
    tooltip,
  });
  switch (channel) {
    case "lan_direct":
      return make("lan", t.channelLan, withRtt(t.routeTipLan));
    case "p2p_direct":
      return make("direct", t.channelDirect, withRtt(t.routeTipDirect));
    case "relay":
      return proxy
        ? make("relay", fmt(t.routeWithProxy, { route: t.channelRelay }), withRtt(t.routeTipRelayProxy))
        : make("relay", t.channelRelay, withRtt(t.routeTipRelay));
    case "open_list":
      return proxy
        ? make("cloud", fmt(t.routeWithProxy, { route: t.channelCloud }), t.routeTipCloudProxy)
        : make("cloud", t.channelCloud, t.routeTipCloud);
    case "lan_bridge":
      return make("phone", t.routePhone, t.routeTipPhone);
    default:
      return null;
  }
}
