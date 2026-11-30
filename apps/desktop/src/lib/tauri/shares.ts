// Creating, receiving and ending shares.
import { invoke } from "@tauri-apps/api/core";
import { call, isTauri } from "./runtime.ts";
import type { ArchiveEncryption, LinkDescription, ShareMode, ShareRecord } from "./types.ts";

export const sharesApi = {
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
   * downloaded (`share_active`) and while its cloud storage copy is being deleted.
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
  /** Select the files a share was created from. */
  revealShare(shareId: string): Promise<void> {
    return call<void>("reveal_share", { shareId });
  },
  /** Whether `path` is an existing folder (where the Open dialog may start). */
  isFolder(path: string): Promise<boolean> {
    return call<boolean>("is_folder", { path });
  },
};
