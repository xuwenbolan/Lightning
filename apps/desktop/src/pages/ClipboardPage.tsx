import { useState } from "react";
import { Copy, Pin, Search, Trash2, Send } from "lucide-react";
import { Badge, Button, Card, Input } from "@/components/ui/primitives";
import { api, type ClipboardItem } from "@/lib/tauri";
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
  const [query, setQuery] = useState("");
  const [draft, setDraft] = useState("");

  const filtered = items.filter((i) =>
    (i.text ?? i.file_name ?? "").toLowerCase().includes(query.toLowerCase())
  );

  async function handlePush() {
    if (!draft.trim()) return;
    await api.pushLocalClipboard(draft);
    setDraft("");
    onRefresh();
  }

  return (
    <div className="space-y-4">
      <div>
        <h2 className="text-lg font-semibold">{t.clipboardTitle}</h2>
        <p className="text-xs text-muted-foreground">{t.clipboardSubtitle}</p>
      </div>

      <div className="flex gap-2">
        <Input
          placeholder={t.clipboardAddPlaceholder}
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && handlePush()}
        />
        <Button onClick={handlePush}>
          <Send className="h-4 w-4" /> {t.clipboardPushBtn}
        </Button>
      </div>

      <div className="relative">
        <Search className="pointer-events-none absolute left-3 top-2.5 h-4 w-4 text-muted-foreground" />
        <Input
          className="pl-9"
          placeholder={t.clipboardSearch}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </div>

      <div className="space-y-2">
        {filtered.length === 0 && (
          <Card className="py-10 text-center text-sm text-muted-foreground">
            {items.length === 0 ? t.clipboardEmpty : t.clipboardNoMatch}
          </Card>
        )}
        {filtered.map((item) => (
          <Card key={item.id} className="flex items-start justify-between gap-3">
            <div className="min-w-0 flex-1 space-y-1">
              <div className="flex items-center gap-2">
                <Badge variant="default">{item.source_device_name}</Badge>
                <span className="text-[11px] text-muted-foreground">
                  {new Date(item.created_at).toLocaleTimeString()}
                </span>
              </div>
              <p className="line-clamp-3 break-words text-sm select-text">
                {item.text ??
                  `${item.kind === "image_png" ? t.clipboardImage : t.clipboardFile} ${item.file_name ?? ""}`}
              </p>
            </div>
            <div className="flex shrink-0 gap-1">
              <Button
                size="icon"
                variant="ghost"
                aria-label={t.clipboardCopy}
                title={t.clipboardCopy}
                onClick={() => item.text && navigator.clipboard.writeText(item.text)}
              >
                <Copy className="h-4 w-4" />
              </Button>
              <Button
                size="icon"
                variant={item.pinned ? "secondary" : "ghost"}
                aria-label={item.pinned ? t.clipboardUnpin : t.clipboardPin}
                title={item.pinned ? t.clipboardUnpin : t.clipboardPin}
                onClick={async () => {
                  await api.setClipboardPinned(item.id, !item.pinned);
                  onRefresh();
                }}
              >
                <Pin className="h-4 w-4" />
              </Button>
              <Button
                size="icon"
                variant="ghost"
                aria-label={t.clipboardDelete}
                title={t.clipboardDelete}
                onClick={async () => {
                  await api.deleteClipboard(item.id);
                  onRefresh();
                }}
              >
                <Trash2 className="h-4 w-4 text-destructive" />
              </Button>
            </div>
          </Card>
        ))}
      </div>
    </div>
  );
}
