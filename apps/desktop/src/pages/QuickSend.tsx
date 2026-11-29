import { useEffect, useState } from "react";
import { CloudUpload, Radio } from "lucide-react";
import { Logo } from "@/components/Logo";
import { Badge, Button, Card } from "@/components/ui/primitives";
import { api, type ShareMode, type ShareRecord } from "@/lib/tauri";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";

export function QuickSend({ locale }: { locale: SupportedLocale }) {
  const t = dictionaries[locale];
  const [paths, setPaths] = useState<string[]>([]);
  const [mode, setMode] = useState<ShareMode>("p2p_seeding");
  const [created, setCreated] = useState<ShareRecord | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    api.onQuickSendPaths((incoming) => {
      setPaths(incoming);
      setCreated(null);
    }).then((fn) => {
      unlisten = fn;
    });
    return () => unlisten?.();
  }, []);

  async function launch() {
    if (paths.length === 0) return;
    const share = await api.createShare({
      paths,
      mode,
      encryption: mode === "open_list_archive" ? "e2ee" : undefined,
      burn_after_read: false,
    });
    setCreated(share);
    navigator.clipboard.writeText(share.share_uri);
  }

  return (
    <div className="native-shell flex h-screen flex-col justify-between p-4 gap-3">
      <div className="space-y-3">
        <div className="flex items-center gap-2 font-semibold text-sm">
          <Logo size={18} /> {t.quickSendTitle}
        </div>
        <Card className="space-y-1.5">
          {paths.length === 0 ? (
            <p className="text-xs text-muted-foreground">{t.quickSendEmpty}</p>
          ) : (
            paths.map((p) => (
              <Badge key={p} variant="default" className="mr-1 max-w-full truncate">
                {p.split(/[\\/]/).pop()}
              </Badge>
            ))
          )}
        </Card>
        <div className="grid grid-cols-2 gap-2">
          <Button
            variant={mode !== "open_list_archive" ? "default" : "outline"}
            onClick={() => setMode("p2p_seeding")}
          >
            <Radio className="h-4 w-4" /> {t.quickModeP2p}
          </Button>
          <Button
            variant={mode === "open_list_archive" ? "default" : "outline"}
            onClick={() => setMode("open_list_archive")}
          >
            <CloudUpload className="h-4 w-4" /> {t.quickModeCloud}
          </Button>
        </div>
        {created && (
          <Card className="text-xs border-emerald-500/40">
            {t.quickCopied}
            <code className="block truncate mt-1">{created.share_uri}</code>
          </Card>
        )}
      </div>
      <Button disabled={paths.length === 0} onClick={launch}>
        {t.quickCreateBtn}
      </Button>
    </div>
  );
}
