// The decision behind `copyText`, without the browser and the shell, so it can be tested.
import type { CopyKind } from "./tauri/index.ts";

/** What the native write answered: done, not offered here (browser preview), or it failed. */
export type NativeOutcome = "done" | "absent" | "failed";

export interface CopyWriters {
  /** The shell's `copy_text`: writes without recording the text in the history or syncing it. */
  native: (text: string) => Promise<NativeOutcome>;
  /** The web APIs. The clipboard watcher cannot tell this write from the user's own copy. */
  web: (text: string) => Promise<boolean>;
}

export interface CopyOptions {
  /**
   * The text is a secret or a link to one (a share link, an invite, a token, a key). Such text
   * must never land in the clipboard history or be synced to other devices, so when the shell
   * offers the native write and it fails, the copy fails: the web APIs would record it.
   * Defaults to true; only text that is safe to record (for example an entry of the history
   * itself) passes false.
   */
  sensitive?: boolean;
  /**
   * Pass `"own_share_link"` only for a link to one of this device's own shares: it then also
   * reaches the clipboards of the user's other desktops (never a history). Anything else is
   * `"private"`, the default.
   */
  kind?: CopyKind;
}

/** Resolves with whether `text` is on the clipboard now; never rejects. */
export async function writeClipboard(
  text: string,
  options: CopyOptions,
  writers: CopyWriters,
): Promise<boolean> {
  const sensitive = options.sensitive ?? true;
  let outcome: NativeOutcome;
  try {
    outcome = await writers.native(text);
  } catch {
    outcome = "failed";
  }
  if (outcome === "done") return true;
  // Without the shell (browser preview) nothing records the clipboard, so the web APIs are fine.
  if (outcome === "failed" && sensitive) return false;
  try {
    return await writers.web(text);
  } catch {
    return false;
  }
}
