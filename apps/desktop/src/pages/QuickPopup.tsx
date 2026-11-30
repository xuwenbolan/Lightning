import { useEffect, useState } from "react";
import { ClipboardBrowser } from "@/components/ClipboardBrowser";
import { SenderMark } from "@/components/requests/RequestBar";
import { PushButton } from "@/components/ui/primitives";
import { useTauriEvent } from "@/lib/hooks";
import { dictionaries, fmt, type SupportedLocale } from "@/lib/i18n";
import { summaryText } from "@/lib/summary";
import { api } from "@/lib/tauri";
import type { CoreData } from "@/state/core-data";
import { pendingRequests } from "@/state/requests-model";

/**
 * Menu-bar (macOS) / tray (Windows) popup: the clipboard history, and a one-line strip while
 * someone is waiting for an answer to a request (design-w2 3.4). Rust places it,
 * shows it and hides it when it loses focus; this side starts fresh on every showing and asks
 * Rust to hide it on Esc or after a copy.
 */
export function QuickPopup({ locale, data }: { locale: SupportedLocale; data: CoreData }) {
  // Hiding goes through Rust: only that path gives keyboard focus back to the app the user
  // came from and keeps the tray toggle in step.
  const hide = () => void api.hideCurrentWindow().catch(() => {});

  // Every showing starts clean: empty search, first row selected, focus in the search field.
  // (The list itself is refetched by the window's data, see state/core-data.ts.)
  const [shown, setShown] = useState(0);
  useTauriEvent(api.onWindowShown, (label) => {
    if (label === "quick-popup") setShown((n) => n + 1);
  });

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      // Esc while an input method is composing cancels the composition, nothing more.
      if (e.key === "Escape" && !e.isComposing && e.keyCode !== 229) hide();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const t = dictionaries[locale];
  const pending = pendingRequests(data.incoming);
  const newest = pending[0];

  return (
    <div className="lt-app lt-popup">
      <ClipboardBrowser
        locale={locale}
        items={data.clipboard}
        data={data}
        compact
        onCopied={hide}
        resetKey={shown}
      />
      {/* After the history in the DOM, so Tab reaches it after the search field and it stays
          out of the list's arrow-key order; drawn on top. No Accept here: who is asking must
          be seen in full first, in the main window. */}
      {newest && (
        <div className="lt-popup-request" role="region" aria-label={t.reqBarLabel}>
          <SenderMark offer={newest} size={24} />
          <span className="lt-truncate">
            {fmt(t.reqPopupLine, {
              name: newest.shown_name,
              summary: summaryText(t, locale, newest.summary),
            })}
          </span>
          <PushButton
            onClick={() => {
              void api.showMainWindow(newest.id).catch(() => {});
            }}
          >
            {t.reqPopupShow}
          </PushButton>
        </div>
      )}
    </div>
  );
}
