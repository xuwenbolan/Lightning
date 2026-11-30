// Share links and invites (and the device codes of 0.1.0) as they arrive from people: pasted with the sentence around
// them, dropped into the wrong field, copied out of a chat bubble. One place decides what a
// piece of text contains, so every field and every page treats it the same way.

/** Mirrors `lightning_proto::TICKET_URI_PREFIX` (links of 0.1.0). */
export const SHARE_LINK_PREFIX = "lightning://v2/";
/** Mirrors `lightning_proto::COMPACT_TICKET_URI_PREFIX` (P2P and cloud links made now). */
export const COMPACT_LINK_PREFIX = "lightning://v3/";
/** Mirrors `lightning_proto::DEVICE_CODE_PREFIX`: 0.1.0 only, refused by the core now. */
export const DEVICE_CODE_PREFIX = "lightning://device/v1/";
/** Mirrors `lightning_proto::INVITE_PREFIX`. */
export const INVITE_PREFIX = "lightning://invite/v1/";

// A v2 link, a device code and an invite are unpadded URL-safe base64, a v3 link lowercase
// base32 (read in any case, as the core does), so the match ends at the first character that
// cannot belong to it: the space, quote, bracket or full stop that follows in a sentence.
const SHARE_LINK = /lightning:\/\/(?:v2\/[A-Za-z0-9_-]+|v3\/[A-Za-z2-7]+)/i;
const DEVICE_CODE = /lightning:\/\/device\/v1\/[A-Za-z0-9_-]+/;
const INVITE = /lightning:\/\/invite\/v1\/[A-Za-z0-9_-]+/;

/** The first share link in `text`, or null. */
export function extractShareLink(text: string): string | null {
  return SHARE_LINK.exec(text)?.[0] ?? null;
}

/** The first device code of 0.1.0 in `text`, or null (pasting one explains what to do now). */
export function extractDeviceCode(text: string): string | null {
  return DEVICE_CODE.exec(text)?.[0] ?? null;
}

/** The first invite in `text`, or null. */
export function extractInvite(text: string): string | null {
  return INVITE.exec(text)?.[0] ?? null;
}

/** What goes into the "add a device" field: an invite, else an old device code, else null. */
export function extractPairingCode(text: string): string | null {
  return extractInvite(text) ?? extractDeviceCode(text);
}

/** What a share link says about itself, for showing before the download starts. */
export interface TicketPreview {
  /**
   * How the link delivers: `p2p`, or from cloud storage encrypted (`open_list_e2ee`) or plain
   * (`open_list_direct`). The names are the `kind` tags of the 0.1.0 cloud tickets; a `cloud`
   * ticket of this version maps onto them by whether it carries a key.
   */
  kind: "p2p" | "open_list_e2ee" | "open_list_direct";
  /** File or folder name; empty when the link does not carry one. */
  name: string;
  folder: boolean;
  /** Only cloud links carry a size. */
  totalBytes: number | null;
  /** Only P2P links can ask for a password. */
  requiresPassword: boolean;
}

function decodeBase64Url(payload: string): Uint8Array {
  const base64 = payload.replace(/-/g, "+").replace(/_/g, "/");
  const binary = atob(base64 + "=".repeat((4 - (base64.length % 4)) % 4));
  return Uint8Array.from(binary, (ch) => ch.charCodeAt(0));
}

/**
 * Read the descriptive part of a share link without contacting anyone. Best effort: the fields
 * are optional in the ticket, and a link this version cannot read is still handed to the core,
 * which is the one that decides whether it is valid. Returns null for anything unreadable.
 */
export function inspectTicket(link: string): TicketPreview | null {
  if (link.slice(0, COMPACT_LINK_PREFIX.length).toLowerCase() === COMPACT_LINK_PREFIX) {
    return inspectCompact(link.slice(COMPACT_LINK_PREFIX.length));
  }
  if (!link.startsWith(SHARE_LINK_PREFIX)) return null;
  let bytes: Uint8Array;
  try {
    bytes = decodeBase64Url(link.slice(SHARE_LINK_PREFIX.length));
  } catch {
    return null;
  }
  return inspectJson(bytes);
}

/** The preview of a ticket written as JSON: a v2 link, or a v3 cloud link after its format. */
function inspectJson(bytes: Uint8Array): TicketPreview | null {
  let ticket: unknown;
  try {
    // Names are UTF-8, which `atob` alone would mangle.
    ticket = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
  } catch {
    return null;
  }
  if (typeof ticket !== "object" || ticket === null) return null;
  const fields = ticket as Record<string, unknown>;
  const text = (value: unknown) => (typeof value === "string" ? value : "");
  const size = (value: unknown) =>
    typeof value === "number" && Number.isFinite(value) && value > 0 ? value : null;
  switch (fields.kind) {
    case "p2p":
      return {
        kind: "p2p",
        name: text(fields.name),
        folder: fields.is_dir === true,
        totalBytes: null,
        requiresPassword: fields.requires_password === true,
      };
    case "open_list_e2ee":
    case "open_list_direct":
      return {
        kind: fields.kind,
        name: text(fields.file_name),
        folder: false,
        totalBytes: size(fields.total_bytes),
        requiresPassword: false,
      };
    case "cloud":
      return {
        kind: typeof fields.key_b64 === "string" ? "open_list_e2ee" : "open_list_direct",
        name: text(fields.file_name),
        folder: false,
        totalBytes: size(fields.total_bytes),
        requiresPassword: false,
      };
    default:
      return null;
  }
}

/** Mirrors the flags of `lightning_proto::CompactShareTicket` (share_link.rs). */
const COMPACT_FORMAT_P2P = 1;
/** A cloud ticket: this format byte, then the ticket as JSON (`share_link.rs` FORMAT_CLOUD). */
const COMPACT_FORMAT_CLOUD = 2;
const COMPACT_FLAG_DIR = 0b01;
const COMPACT_FLAG_PASSWORD = 0b10;
/** Format, flags, share id, node id, root hash. */
const COMPACT_FIXED_LEN = 2 + 16 + 32 + 32;
const BASE32 = "abcdefghijklmnopqrstuvwxyz234567";

function decodeBase32(payload: string): Uint8Array | null {
  const out: number[] = [];
  let buffer = 0;
  let bits = 0;
  for (const char of payload.toLowerCase()) {
    const value = BASE32.indexOf(char);
    if (value < 0) return null;
    buffer = ((buffer << 5) | value) & 0xffff;
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      out.push((buffer >> bits) & 0xff);
    }
  }
  return Uint8Array.from(out);
}

/**
 * A v3 P2P link names no file: only whether it is a folder and needs a password; a v3 cloud
 * link carries its ticket as JSON. The core decides whether the link is good; this only reads
 * what it can show beforehand.
 */
function inspectCompact(payload: string): TicketPreview | null {
  const bytes = decodeBase32(payload);
  if (bytes && bytes[0] === COMPACT_FORMAT_CLOUD) {
    const preview = inspectJson(bytes.subarray(1));
    return preview && preview.kind !== "p2p" ? preview : null;
  }
  if (!bytes || bytes.length < COMPACT_FIXED_LEN || bytes[0] !== COMPACT_FORMAT_P2P) return null;
  const flags = bytes[1];
  return {
    kind: "p2p",
    name: "",
    folder: (flags & COMPACT_FLAG_DIR) !== 0,
    totalBytes: null,
    requiresPassword: (flags & COMPACT_FLAG_PASSWORD) !== 0,
  };
}

/**
 * Absolute file paths in pasted text, one per line: what "Copy as Pathname" (Finder) and
 * "Copy as path" (Explorer, which wraps each in quotes) put on the clipboard. Anything that is
 * not an absolute path is ignored, so ordinary text yields nothing.
 */
export function pathsFromText(text: string): string[] {
  const paths = text
    .split(/\r?\n/)
    .map((line) => line.trim().replace(/^"(.*)"$/, "$1"))
    .filter((line) => /^(\/|[A-Za-z]:[\\/]|\\\\)/.test(line) && !line.includes("://"));
  return [...new Set(paths)];
}
