// Clipboard history and copying for the user.
import { invoke } from "@tauri-apps/api/core";
import { ABSENT, call, callOptional, isTauri } from "./runtime.ts";
import type { ClipboardItem, CopyKind } from "./types.ts";

export const clipboardApi = {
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

  /**
   * Write text to the system clipboard from Rust, where no focus or user gesture is needed.
   * `ABSENT` in the browser preview, where the caller falls back to the web APIs.
   */
  copyText(text: string, kind: CopyKind = "private"): Promise<void | typeof ABSENT> {
    return callOptional<void>("copy_text", { text, kind });
  },
};
