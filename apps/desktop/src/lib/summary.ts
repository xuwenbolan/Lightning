// What a send or a request is, in words: its items, its names and how long it lasts. One
// helper each (design-w2 0.4), so the bar, the sheet, the rows and the tiles say the same thing.
import { fmt, plural, type Dictionary, type SupportedLocale } from "./i18n/index.ts";
import type { OfferSummary } from "./tauri/index.ts";

/** Longest name shown before it is cut in the middle. */
export const NAME_MAX = 40;

/**
 * `name` cut in the middle to at most `max` characters, keeping the extension:
 * "Quarterly-report-final-final.pdf" → "Quarterly-rep…nal-final.pdf". Counts code points, so
 * a CJK name or an emoji is never split in half.
 */
export function truncateMiddle(name: string, max = NAME_MAX): string {
  const chars = [...name];
  if (chars.length <= max) return name;
  const dot = name.lastIndexOf(".");
  // An extension is the short tail after the last dot; "archive.tar.gz" keeps ".gz".
  const ext = dot > 0 && name.length - dot <= 8 ? [...name.slice(dot)] : [];
  const room = max - 1 - ext.length;
  const stem = chars.slice(0, chars.length - ext.length);
  const head = Math.ceil(room / 2);
  const tail = room - head;
  return [...stem.slice(0, head), "…", ...stem.slice(stem.length - tail), ...ext].join("");
}

/**
 * The summary as a phrase: one file by name, a folder by name, several items by number, and
 * "Files" when the sender did not say (a sender that predates summaries).
 */
export function summaryText(t: Dictionary, locale: SupportedLocale, summary: OfferSummary): string {
  const names = summary.top_names ?? [];
  const name = summary.name || names[0] || "";
  if (summary.file_count === 0 && !summary.is_dir) return t.summaryFiles;
  if (summary.is_dir && names.length <= 1 && name) {
    return fmt(t.summaryFolder, { name: truncateMiddle(name) });
  }
  if (summary.file_count === 1 && names.length <= 1 && name) {
    return fmt(t.summaryOne, { name: truncateMiddle(name) });
  }
  return plural(locale, t.summaryItems, Math.max(summary.file_count, names.length));
}

/** The full name behind `summaryText`, for a `title` (empty when the phrase is a count). */
export function summaryTitle(summary: OfferSummary): string {
  const names = summary.top_names ?? [];
  return names.length > 1 ? names.join("\n") : summary.name || names[0] || "";
}

/**
 * The summary of an outgoing send, from the fields on the offer itself. Its name is the one
 * item's (file or folder) or the core's "N items" for several; its count is of files, so a
 * folder of 40 photos is still the one item "Photos".
 */
export function sendSummary(send: {
  name: string;
  file_count: number;
  total_bytes: number;
}): OfferSummary {
  const many = /^(\d+) items$/.exec(send.name);
  if (many) {
    return { name: "", file_count: Number(many[1]), total_bytes: send.total_bytes, is_dir: false };
  }
  return { name: send.name, file_count: 1, total_bytes: send.total_bytes, is_dir: false, top_names: [send.name] };
}

/**
 * "Expires in 23 h" / "Expires in 42 min" / "Expires in less than a minute"; null once it
 * has expired.
 */
export function expiryText(
  t: Dictionary,
  locale: SupportedLocale,
  iso: string,
  now = Date.now(),
): string | null {
  const left = Date.parse(iso) - now;
  if (!Number.isFinite(left) || left <= 0) return null;
  const minutes = Math.floor(left / 60_000);
  if (minutes < 1) return t.expiresSoon;
  if (minutes < 60) return plural(locale, t.expiresInMinutes, minutes);
  return plural(locale, t.expiresInHours, Math.floor(minutes / 60));
}

/** Whole minutes until `iso` (at least 0), for "Next try in 2 min". */
export function minutesUntil(iso: string, now = Date.now()): number {
  const left = Date.parse(iso) - now;
  return Number.isFinite(left) && left > 0 ? Math.ceil(left / 60_000) : 0;
}

/**
 * Chinese corner quotes carry their own space: a " · " next to one loses the space on that
 * side (安娜 ·「a.pdf」· 2 MB).
 */
export function tightQuotes(text: string): string {
  return text.replace(/ · 「/g, " ·「").replace(/」 · /g, "」· ");
}

/** Parts of a row's line, joined with " · " (see `tightQuotes`). */
export function metaLine(parts: readonly (string | null | undefined)[]): string {
  return tightQuotes(parts.filter(Boolean).join(" · "));
}
