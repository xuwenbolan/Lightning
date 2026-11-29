import { ClipboardBrowser } from "@/components/ClipboardBrowser";
import { Toolbar } from "@/components/ui/primitives";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";
import type { CoreData } from "@/state/core-data";

export function ClipboardPage({ locale, data }: { locale: SupportedLocale; data: CoreData }) {
  const t = dictionaries[locale];
  return (
    <div className="lt-page">
      <Toolbar title={t.clipboardTitle} />
      <ClipboardBrowser locale={locale} items={data.clipboard} data={data} />
    </div>
  );
}
