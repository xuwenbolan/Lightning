import { ClipboardBrowser } from "@/components/ClipboardBrowser";
import { Toolbar } from "@/components/ui/primitives";
import { type ClipboardItem } from "@/lib/tauri";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";

export function ClipboardPage({
  locale,
  items,
  onRefresh,
}: {
  locale: SupportedLocale;
  items: ClipboardItem[];
  onRefresh: () => void;
}) {
  const t = dictionaries[locale];
  return (
    <div className="lt-page">
      <Toolbar title={t.clipboardTitle}>
        <span className="lt-secondary lt-small lt-truncate">{t.clipboardSubtitle}</span>
      </Toolbar>
      <ClipboardBrowser locale={locale} items={items} onRefresh={onRefresh} />
    </div>
  );
}
