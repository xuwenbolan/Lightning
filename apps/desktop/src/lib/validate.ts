// What the forms accept. Each rule answers with the value to send, or the reason it cannot be
// sent, so a field can say what is wrong before anything reaches the core.

/** `u32::MAX`: the type of `CreateShareRequest.max_downloads`. */
const U32_MAX = 4_294_967_295;

export type DownloadLimit =
  /** `undefined` means no limit. */
  { ok: true; value: number | undefined } | { ok: false };

/**
 * The download-limit field. Blank and 0 both mean "no limit": the placeholder says so, and a
 * limit of 0 would make a link nobody can open. Anything that is not a whole number is refused.
 */
export function parseDownloadLimit(raw: string): DownloadLimit {
  const text = raw.trim();
  if (text === "") return { ok: true, value: undefined };
  if (!/^\d+$/.test(text)) return { ok: false };
  const value = Number(text);
  if (value > U32_MAX) return { ok: false };
  return { ok: true, value: value === 0 ? undefined : value };
}

export type UrlProblem = "scheme" | "invalid";

/**
 * Check an optional URL field. Returns null when it is blank or usable, otherwise why not:
 * "scheme" when it would be fine with one of `schemes` in front, "invalid" for the rest.
 * Same rule as `NetworkConfig::relay_url` in the core: it must parse, use an allowed scheme
 * and name a host (`relay.example.com:443` parses, with "relay.example.com" as its scheme).
 */
export function urlProblem(raw: string, schemes: readonly string[] = ["http", "https"]): UrlProblem | null {
  const text = raw.trim();
  if (text === "") return null;
  if (/\s/.test(text)) return "invalid";
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    // No scheme at all ("relay.example.com") is the usual slip.
    return /^[\w.-]+(:\d+)?(\/.*)?$/.test(text) ? "scheme" : "invalid";
  }
  if (!schemes.includes(url.protocol.slice(0, -1))) {
    // "http://" where only https is allowed, or "host:443", which parses with the host as its
    // scheme: either way the fix is the prefix.
    return /^https?:\/\/[^/]/i.test(text) || /^[\w.-]+:\d+(\/.*)?$/.test(text)
      ? "scheme"
      : "invalid";
  }
  return url.hostname === "" ? "invalid" : null;
}

/** The update mirror and endpoint: the shell refuses anything but TLS for what it installs. */
export const HTTPS_ONLY = ["https"] as const;

/** Schemes the updater's proxy accepts (reqwest: HTTP and SOCKS5). */
export const PROXY_SCHEMES = ["http", "https", "socks5", "socks5h"] as const;

/** Longest device name the UI accepts; names appear in lists, tiles and the device code. */
export const DEVICE_NAME_MAX = 64;

/** A device name as it will be saved, or null when there is nothing left after trimming. */
export function cleanDeviceName(raw: string): string | null {
  const name = raw.trim().replace(/\s+/g, " ");
  if (name === "") return null;
  return [...name].slice(0, DEVICE_NAME_MAX).join("");
}

export type ComboProblem =
  /** No Ctrl / Alt / Cmd: the combo would swallow ordinary typing system-wide. */
  | "modifier"
  /** Same as the app's other global shortcut. */
  | "duplicate";

const STRONG_MODIFIERS = new Set(["Ctrl", "Alt", "Cmd", "Super"]);

/**
 * Whether a recorded combo ("Shift+V", "Cmd+Shift+L") can be a global shortcut. Shift alone is
 * not enough for a letter, digit or symbol; a function key needs no modifier at all.
 */
export function comboProblem(combo: string, other: string): ComboProblem | null {
  const parts = combo.split("+");
  const key = parts[parts.length - 1] ?? "";
  const strong = parts.slice(0, -1).some((part) => STRONG_MODIFIERS.has(part));
  if (!strong && !/^F\d{1,2}$/.test(key)) return "modifier";
  if (other !== "" && sameCombo(combo, other)) return "duplicate";
  return null;
}

/** Two combo strings name the same keys, whatever the order of their modifiers. */
export function sameCombo(a: string, b: string): boolean {
  const norm = (combo: string) => combo.toLowerCase().split("+").sort().join("+");
  return norm(a) === norm(b);
}
