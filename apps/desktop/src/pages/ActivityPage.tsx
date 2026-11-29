import { useState } from "react";
import { Copy, Trash2, Radio, Cloud, ArrowDownLeft, ArrowUpRight } from "lucide-react";
import { Badge, Button, Card } from "@/components/ui/primitives";
import {
  api,
  type ChannelKind,
  type ShareRecord,
  type TransferProgressEvent,
} from "@/lib/tauri";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";
import { formatBytes } from "@/lib/utils";

function ChannelBadge({ channel, rtt }: { channel: ChannelKind; rtt?: number | null }) {
  const map: Record<ChannelKind, { label: string; variant: "success" | "default" | "warning" | "secondary" }> = {
    lan_direct: { label: "LAN Direct", variant: "success" },
    p2p_direct: { label: "P2P Direct", variant: "default" },
    relay: { label: "Relay", variant: "warning" },
    open_list: { label: "OpenList", variant: "secondary" },
    lan_bridge: { label: "iOS LAN", variant: "success" },
    unknown: { label: "Auto", variant: "secondary" },
  };
  const info = map[channel];
  return (
    <Badge variant={info.variant}>
      {info.label}
      {rtt != null ? ` · ${rtt}ms` : ""}
    </Badge>
  );
}

export function ActivityPage({
  locale,
  shares,
  transfers,
  onRefresh,
}: {
  locale: SupportedLocale;
  shares: ShareRecord[];
  transfers: TransferProgressEvent[];
  onRefresh: () => void;
}) {
  const t = dictionaries[locale];
  const [tab, setTab] = useState<"shares" | "transfers">("shares");

  async function handleRevoke(id: string) {
    await api.revokeShare(id);
    onRefresh();
  }

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <h2 className="text-lg font-semibold">{t.navActivity}</h2>
        <div className="flex gap-1.5 rounded-lg bg-muted p-1">
          <Button
            size="sm"
            variant={tab === "shares" ? "default" : "ghost"}
            onClick={() => setTab("shares")}
          >
            {t.tabShares} ({shares.filter((s) => s.status === "active").length})
          </Button>
          <Button
            size="sm"
            variant={tab === "transfers" ? "default" : "ghost"}
            onClick={() => setTab("transfers")}
          >
            {t.tabTransfers} ({transfers.length})
          </Button>
        </div>
      </div>

      {tab === "shares" ? (
        shares.length === 0 ? (
          <Card className="py-10 text-center text-sm text-muted-foreground">{t.emptyShares}</Card>
        ) : (
          <div className="space-y-2.5">
            {shares.map((s) => (
              <Card key={s.id} className="flex items-center justify-between gap-4">
                <div className="min-w-0 space-y-1">
                  <div className="flex items-center gap-2">
                    {s.mode === "open_list_archive" ? (
                      <Cloud className="h-4 w-4 text-primary shrink-0" />
                    ) : (
                      <Radio className="h-4 w-4 text-emerald-500 shrink-0" />
                    )}
                    <span className="truncate font-medium text-sm">{s.name}</span>
                    <Badge variant={s.status === "active" ? "success" : "secondary"}>
                      {s.status}
                    </Badge>
                  </div>
                  <div className="text-xs text-muted-foreground">
                    {formatBytes(s.total_bytes)} · {s.file_count} item(s) · Downloads: {s.downloads}
                    {s.policy.max_downloads ? `/${s.policy.max_downloads}` : ""}
                  </div>
                </div>
                <div className="flex shrink-0 gap-1.5">
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => navigator.clipboard.writeText(s.share_uri)}
                  >
                    <Copy className="h-3.5 w-3.5" /> {t.copyTicket}
                  </Button>
                  {s.status === "active" && (
                    <Button size="sm" variant="destructive" onClick={() => handleRevoke(s.id)}>
                      <Trash2 className="h-3.5 w-3.5" /> {t.revokeBtn}
                    </Button>
                  )}
                </div>
              </Card>
            ))}
          </div>
        )
      ) : transfers.length === 0 ? (
        <Card className="py-10 text-center text-sm text-muted-foreground">{t.emptyTransfers}</Card>
      ) : (
        <div className="space-y-2.5">
          {transfers.map((tr) => (
            <Card key={tr.task_id} className="flex items-center justify-between gap-4">
              <div className="min-w-0 space-y-1">
                <div className="flex items-center gap-2">
                  {tr.direction === "send" ? (
                    <ArrowUpRight className="h-4 w-4 text-primary" />
                  ) : (
                    <ArrowDownLeft className="h-4 w-4 text-emerald-500" />
                  )}
                  <span className="truncate font-medium text-sm">{tr.name}</span>
                  <ChannelBadge channel={tr.channel} rtt={tr.rtt_ms} />
                </div>
                <div className="text-xs text-muted-foreground">
                  {formatBytes(tr.bytes_done)} / {formatBytes(tr.total_bytes)} · {tr.state}
                </div>
              </div>
              <Badge variant={tr.state === "completed" ? "success" : "secondary"}>
                {tr.state}
              </Badge>
            </Card>
          ))}
        </div>
      )}
    </div>
  );
}
