import { useEffect } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ClipboardBrowser } from "@/components/ClipboardBrowser";
import { isTauri, type ClipboardItem } from "@/lib/tauri";
import { type SupportedLocale } from "@/lib/i18n";

/** Menu-bar (macOS) / tray (Windows) popup: the clipboard history, nothing else. Esc closes it. */
export function QuickPopup({
  locale,
  clipboard,
  onRefresh,
}: {
  locale: SupportedLocale;
  clipboard: ClipboardItem[];
  onRefresh: () => void;
}) {
  const hide = () => {
    if (isTauri()) getCurrentWindow().hide();
  };

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape") hide();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  return (
    <div className="lt-app lt-popup">
      <ClipboardBrowser
        locale={locale}
        items={clipboard}
        onRefresh={onRefresh}
        compact
        onCopied={hide}
      />
    </div>
  );
}
