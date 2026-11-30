// Activity: transfers and their files.
import { invoke } from "@tauri-apps/api/core";
import { call, isTauri } from "./runtime.ts";
import type { OpenOutcome, TransferProgressEvent } from "./types.ts";

export const transfersApi = {
  async listTransfers(): Promise<TransferProgressEvent[]> {
    if (!isTauri()) return [];
    return invoke<TransferProgressEvent[]>("list_transfers");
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
};
