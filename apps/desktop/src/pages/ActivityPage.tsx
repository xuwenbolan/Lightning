import { useState } from "react";
import { Copy, Trash2, Radio, Cloud, ArrowDownLeft, ArrowUpRight } from "lucide-react";
import { Badge, Button, Card } from "@/components/ui/primitives";
import {
  api,
  type ChannelKind,
  type ShareRecord,
  type TransferProgressEvent,
} from "@/lib/tauri";
import { dictionaries, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { formatBytes } from "@/lib/utils";

type ShareStatus = ShareRecord["status"];
type TransferState = TransferProgressEvent["state"];

function shareStatusLabel(t: Dictionary, status: ShareStatus): string {
  const map: Record<ShareStatus, string> = {
    active: t.statusActive,
    completed: t.statusCompleted,
    expired: t.statusExpired,
    revoked: t.statusRevoked,
    failed: t.statusFailed,
  };
  return map[status];
}

function transferStateLabel(t: Dictionary, state: TransferState): string {
  const map: Record<TransferState, string> = {
    queued: t.stateQueued,
    connecting: t.stateConnecting,
    transferring: t.stateTransferring,
    paused: t.statePaused,
    completed: t.stateCompleted,
    failed: t.stateFailed,
    cancelled: t.stateCancelled,
  };
  return map[state];
}

function ChannelBadge({
  t,
  channel,
  rtt,
}: {
  t: Dictionary;
  channel: ChannelKind;
  rtt?: number | null;
}) {
  const map: Record<ChannelKind, { label: string; variant: "success" | "default" | "warning" | "secondary" }> = {
    lan_direct: { label: t.channelLan, variant: "success" },
    p2p_direct: { label: t.channelDirect, variant: "default" },
    relay: { label: t.channelRelay, variant: "warning" },
    open_list: { label: t.channelOpenList, variant: "secondary" },
    lan_bridge: { label: t.channelIos, variant: "success" },
    unknown: { label: t.channelAuto, variant: "secondary" },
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
                      {shareStatusLabel(t, s.status)}
                    </Badge>
                  </div>
                  <div className="text-xs text-muted-foreground">
                    {formatBytes(s.total_bytes)} · {t.shareItems.replace("{n}", String(s.file_count))} ·{" "}
                    {s.policy.max_downloads
                      ? t.shareDownloadsOf
                          .replace("{n}", String(s.downloads))
                          .replace("{max}", String(s.policy.max_downloads))
                      : t.shareDownloads.replace("{n}", String(s.downloads))}
                  </div>
                </div>
                <div className="flex shrink-0 gap-1.5">
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => navigator.clipboard.writeText(s.share_uri)}
                  >
                    <Copy className="h-3.5 w-3.5" /> {t.copyLink}
                  </Button>
                  {s.status === "active" && (
                    <Button size="sm" variant="destructive" onClick={() => handleRevoke(s.id)}>
                      <Trash2 className="h-3.5 w-3.5" /> {t.stopShare}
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
                  <ChannelBadge t={t} channel={tr.channel} rtt={tr.rtt_ms} />
                </div>
                <div className="text-xs text-muted-foreground">
                  {formatBytes(tr.bytes_done)} / {formatBytes(tr.total_bytes)}
                </div>
              </div>
              <Badge variant={tr.state === "completed" ? "success" : "secondary"}>
                {transferStateLabel(t, tr.state)}
              </Badge>
            </Card>
          ))}
        </div>
      )}
    </div>
  );
}
