import { useEffect, useState } from "react";
import { ClipboardBrowser } from "@/components/ClipboardBrowser";
import { useTauriEvent } from "@/lib/hooks";
import { type SupportedLocale } from "@/lib/i18n";
import { api } from "@/lib/tauri";
import type { CoreData } from "@/state/core-data";

/**
 * Menu-bar (macOS) / tray (Windows) popup: the clipboard history, nothing else. Rust places it,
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
    </div>
  );
}
