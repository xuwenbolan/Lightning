// The one way text reaches the system clipboard. `navigator.clipboard` needs a focused document
// (Chromium) or a live user gesture (WebKit), and both are gone after a long await such as an
// upload, so the write goes through Rust when the shell offers it and falls back to the web
// APIs otherwise. The result is always reported: no caller may assume the copy worked.
//
// The Rust write keeps the text out of the clipboard history and away from other devices; the
// web APIs cannot. So a sensitive copy (the default) is not retried through them when the Rust
// write fails: the caller shows that the copy failed instead. See `copy-core.ts`.
import { type CopyOptions, writeClipboard } from "./copy-core.ts";
import { ABSENT, api } from "./tauri/index.ts";

/** Synchronous copy through a selection; works without the async Clipboard API's conditions. */
function copyThroughSelection(text: string): boolean {
  const buffer = document.createElement("textarea");
  buffer.value = text;
  buffer.setAttribute("readonly", "");
  buffer.setAttribute("aria-hidden", "true");
  // Off-screen but selectable (the page itself is `user-select: none`).
  buffer.style.cssText = "position:fixed;top:0;left:-9999px;opacity:0;user-select:text";
  const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  document.body.appendChild(buffer);
  try {
    buffer.select();
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    buffer.remove();
    previous?.focus({ preventScroll: true });
  }
}

/**
 * Put `text` on the system clipboard. Resolves with whether it is there now; never rejects.
 * Sensitive unless `{ sensitive: false }` is passed (see `CopyOptions`).
 */
export function copyText(text: string, options: CopyOptions = {}): Promise<boolean> {
  return writeClipboard(text, options, {
    native: async (value) =>
      (await api.copyText(value, options.kind)) === ABSENT ? "absent" : "done",
    web: async (value) => {
      try {
        await navigator.clipboard.writeText(value);
        return true;
      } catch {
        return copyThroughSelection(value);
      }
    },
  });
}
