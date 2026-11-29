import { getAllWebviewWindows } from "@tauri-apps/api/webviewWindow";
import { Copy, ExternalLink, Radio } from "lucide-react";
import { Logo } from "@/components/Logo";
import { Badge, Button, Card } from "@/components/ui/primitives";
import { isTauri, type ClipboardItem, type ShareRecord } from "@/lib/tauri";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";

export function QuickPopup({
  locale,
  clipboard,
  shares,
}: {
  locale: SupportedLocale;
  clipboard: ClipboardItem[];
  shares: ShareRecord[];
}) {
  const t = dictionaries[locale];
  const activeCount = shares.filter((s) => s.status === "active").length;

  async function openMainWindow() {
    if (!isTauri()) return;
    const wins = await getAllWebviewWindows();
    const main = wins.find((w) => w.label === "main");
    if (main) {
      await main.show();
      await main.setFocus();
    }
  }

  return (
    <div className="native-shell flex h-screen flex-col p-3 gap-3">
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-2 font-semibold text-sm">
          <Logo size={18} /> Lightning
        </div>
        <Badge variant="success" title={t.quickActiveShares.replace("{n}", String(activeCount))}>
          <Radio className="h-3 w-3" /> {t.quickActiveShares.replace("{n}", String(activeCount))}
        </Badge>
      </div>

      <div className="flex-1 space-y-2 overflow-y-auto">
        {clipboard.slice(0, 6).map((item) => (
          <Card
            key={item.id}
            onClick={() => item.text && navigator.clipboard.writeText(item.text)}
            className="cursor-pointer p-2.5 hover:border-primary/50"
          >
            <div className="flex items-center justify-between text-[11px] text-muted-foreground">
              <span>{item.source_device_name}</span>
              <Copy className="h-3 w-3" />
            </div>
            <p className="mt-1 line-clamp-2 text-xs">
              {item.text ?? (item.kind === "image_png" ? t.clipboardImage : t.clipboardFile)}
            </p>
          </Card>
        ))}
      </div>

      <Button size="sm" variant="secondary" className="w-full" onClick={openMainWindow}>
        <ExternalLink className="h-3.5 w-3.5" /> {t.quickPopupOpenMain}
      </Button>
    </div>
  );
}
