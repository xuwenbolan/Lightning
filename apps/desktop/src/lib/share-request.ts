// From the link options of the Transfer page (and Quick Send) to the `create_share` request.
import { parseDownloadLimit } from "./validate.ts";
import type { ArchiveEncryption, ShareMode } from "./tauri/index.ts";

export interface LinkOptions {
  /** How the link delivers: straight from this device, or through the user's OpenList. */
  mode: Extract<ShareMode, "p2p_seeding" | "open_list_archive">;
  encryption: ArchiveEncryption;
  password: string;
  /** Hours as a decimal string; "" means the link never expires. */
  ttlHours: string;
  /** Free text from the field; "" means no limit. */
  maxDownloads: string;
  burnAfterRead: boolean;
}

export const DEFAULT_LINK_OPTIONS: LinkOptions = {
  mode: "p2p_seeding",
  encryption: "e2ee",
  password: "",
  ttlHours: "24",
  maxDownloads: "",
  burnAfterRead: false,
};

export interface ShareRequest {
  paths: string[];
  mode: ShareMode;
  encryption?: ArchiveEncryption;
  password?: string;
  ttl_hours?: number;
  max_downloads?: number;
  burn_after_read: boolean;
}

/**
 * The request for these options, or null when a field holds something that cannot be sent.
 * Password, download limit and burn-after-read are enforced by this device and so only exist
 * for a peer-to-peer link; an OpenList link has encryption and an expiry.
 */
export function shareRequest(paths: string[], options: LinkOptions): ShareRequest | null {
  if (paths.length === 0) return null;
  const ttl = options.ttlHours === "" ? undefined : Number(options.ttlHours);
  if (ttl !== undefined && !(Number.isInteger(ttl) && ttl > 0)) return null;
  if (options.mode === "open_list_archive") {
    return {
      paths,
      mode: options.mode,
      encryption: options.encryption,
      ttl_hours: ttl,
      burn_after_read: false,
    };
  }
  // Burn-after-read is a limit of one; the field is ignored (and disabled) while it is on.
  const limit = options.burnAfterRead
    ? ({ ok: true, value: undefined } as const)
    : parseDownloadLimit(options.maxDownloads);
  if (!limit.ok) return null;
  return {
    paths,
    mode: options.mode,
    password: options.password.trim() || undefined,
    ttl_hours: ttl,
    max_downloads: limit.value,
    burn_after_read: options.burnAfterRead,
  };
}
