import { useState } from "react";
import {
  ArrowDownLeft,
  ArrowUpRight,
  Check,
  CheckCircle2,
  Cloud,
  Copy,
  History,
  Link2,
  Radio,
  XCircle,
} from "lucide-react";
import {
  EmptyState,
  Group,
  IconButton,
  Progress,
  PushButton,
  Row,
  Segmented,
  Toolbar,
} from "@/components/ui/primitives";
import { FileThumb } from "@/components/FileThumb";
import { api, type ShareRecord, type TransferProgressEvent } from "@/lib/tauri";
import { dictionaries, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { channelLabel, fileIcon, relativeTime } from "@/lib/present";
import { formatBytes } from "@/lib/utils";

const RUNNING: TransferProgressEvent["state"][] = [
  "queued",
  "connecting",
  "transferring",
  "paused",
];

function shareStatusLabel(t: Dictionary, status: ShareRecord["status"]): string {
  const map: Record<ShareRecord["status"], string> = {
    active: t.statusActive,
    completed: t.statusCompleted,
    expired: t.statusExpired,
    revoked: t.statusRevoked,
    failed: t.statusFailed,
  };
  return map[status];
}

function transferStateLabel(t: Dictionary, state: TransferProgressEvent["state"]): string {
  const map: Record<TransferProgressEvent["state"], string> = {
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
  const [tab, setTab] = useState<"transfers" | "shares">("transfers");
  const [scrolled, setScrolled] = useState(false);

  const running = transfers.filter((tr) => RUNNING.includes(tr.state));
  const finished = transfers.filter((tr) => !RUNNING.includes(tr.state));
  const activeShares = shares.filter((s) => s.status === "active");
  const endedShares = shares.filter((s) => s.status !== "active");

  return (
    <div className="lt-page">
      <Toolbar title={t.navActivity} scrolled={scrolled}>
        <Segmented
          value={tab}
          onChange={setTab}
          options={[
            {
              value: "transfers",
              label: running.length ? `${t.tabTransfers} · ${running.length}` : t.tabTransfers,
            },
            {
              value: "shares",
              label: activeShares.length ? `${t.tabShares} · ${activeShares.length}` : t.tabShares,
            },
          ]}
        />
      </Toolbar>

      <div className="lt-scroll" onScroll={(e) => setScrolled(e.currentTarget.scrollTop > 0)}>
        <div className="lt-column">
          {tab === "transfers" ? (
            transfers.length === 0 ? (
              <EmptyState
                icon={History}
                title={t.emptyTransfers}
                description={t.emptyTransfersDesc}
              />
            ) : (
              <>
                {running.length > 0 && (
                  <>
                    <div className="lt-caption">{t.activityRunning}</div>
                    <Group>
                      {running.map((tr) => (
                        <RunningRow key={tr.task_id} t={t} tr={tr} />
                      ))}
                    </Group>
                  </>
                )}
                {finished.length > 0 && (
                  <>
                    <div className="lt-caption">{t.activityRecent}</div>
                    <Group>
                      {finished.map((tr) => (
                        <FinishedRow key={tr.task_id} t={t} locale={locale} tr={tr} />
                      ))}
                    </Group>
                  </>
                )}
              </>
            )
          ) : shares.length === 0 ? (
            <EmptyState icon={Link2} title={t.emptySharesTitle} description={t.emptyShares} />
          ) : (
            <>
              {activeShares.length > 0 && (
                <>
                  <div className="lt-caption">{t.activitySharing}</div>
                  <Group>
                    {activeShares.map((s) => (
                      <ShareRow key={s.id} t={t} locale={locale} share={s} onRefresh={onRefresh} />
                    ))}
                  </Group>
                </>
              )}
              {endedShares.length > 0 && (
                <>
                  <div className="lt-caption">{t.activityEnded}</div>
                  <Group>
                    {endedShares.map((s) => (
                      <ShareRow key={s.id} t={t} locale={locale} share={s} onRefresh={onRefresh} />
                    ))}
                  </Group>
                </>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}

function RunningRow({ t, tr }: { t: Dictionary; tr: TransferProgressEvent }) {
  const fraction = tr.total_bytes > 0 ? tr.bytes_done / tr.total_bytes : undefined;
  const meta = [
    tr.total_bytes > 0
      ? `${formatBytes(tr.bytes_done)} / ${formatBytes(tr.total_bytes)}`
      : transferStateLabel(t, tr.state),
    tr.speed_bps > 0 ? `${formatBytes(tr.speed_bps)}/s` : null,
    tr.channel !== "unknown" ? channelLabel(t, tr.channel) : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Row
      leading={<FileThumb path={tr.local_path} icon={fileIcon(tr.name)} />}
      label={tr.name}
      description={
        <span className="flex flex-col gap-1.5" style={{ paddingTop: 3 }}>
          <Progress value={tr.state === "transferring" ? fraction : undefined} label={tr.name} />
          <span>{meta}</span>
        </span>
      }
    />
  );
}

function FinishedRow({
  t,
  locale,
  tr,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  tr: TransferProgressEvent;
}) {
  const ok = tr.state === "completed";
  const Direction = tr.direction === "send" ? ArrowUpRight : ArrowDownLeft;
  const meta = [
    tr.total_bytes > 0 ? formatBytes(tr.total_bytes) : null,
    tr.channel !== "unknown" ? channelLabel(t, tr.channel) : null,
    relativeTime(locale, tr.updated_at),
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Row
      leading={<FileThumb path={tr.local_path} icon={fileIcon(tr.name)} />}
      label={
        <span className="inline-flex max-w-full items-center gap-1.5">
          <span className="lt-truncate">{tr.name}</span>
          <Direction
            className="h-3.5 w-3.5 shrink-0"
            style={{ color: "var(--label-3)" }}
            aria-label={tr.direction === "send" ? t.directionSent : t.directionReceived}
          />
        </span>
      }
      description={ok ? meta : (tr.error ?? transferStateLabel(t, tr.state))}
    >
      {ok ? (
        <CheckCircle2
          className="h-4 w-4"
          style={{ color: "var(--ok)" }}
          aria-label={t.stateCompleted}
        />
      ) : (
        <XCircle
          className="h-4 w-4"
          style={{ color: "var(--danger)" }}
          aria-label={transferStateLabel(t, tr.state)}
        />
      )}
    </Row>
  );
}

function ShareRow({
  t,
  locale,
  share,
  onRefresh,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  share: ShareRecord;
  onRefresh: () => void;
}) {
  const [copied, setCopied] = useState(false);
  const active = share.status === "active";
  const viaOpenList = share.mode === "open_list_archive";
  const downloads = share.policy.max_downloads
    ? t.shareDownloadsOf
        .replace("{n}", String(share.downloads))
        .replace("{max}", String(share.policy.max_downloads))
    : t.shareDownloads.replace("{n}", String(share.downloads));
  const meta = active
    ? [
        viaOpenList ? t.methodOpenList : t.methodDirect,
        formatBytes(share.total_bytes),
        !viaOpenList ? downloads : null,
        share.policy.expires_at
          ? t.shareExpiresRel.replace("{t}", relativeTime(locale, share.policy.expires_at))
          : t.limitsSummaryNever,
      ]
    : [
        shareStatusLabel(t, share.status),
        formatBytes(share.total_bytes),
        relativeTime(locale, share.created_at),
      ];

  return (
    <Row
      leading={
        <FileThumb
          path={share.source_paths.length === 1 ? share.source_paths[0] : null}
          icon={viaOpenList ? Cloud : Radio}
        />
      }
      label={<span style={active ? undefined : { color: "var(--label-2)" }}>{share.name}</span>}
      description={meta.filter(Boolean).join(" · ")}
    >
      {active && (
        <>
          <IconButton
            aria-label={t.copyLink}
            title={copied ? t.copied : t.copyLink}
            onClick={async () => {
              await navigator.clipboard.writeText(share.share_uri);
              setCopied(true);
              setTimeout(() => setCopied(false), 1400);
            }}
          >
            {copied ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
          </IconButton>
          <PushButton
            className="lt-btn-danger"
            onClick={async () => {
              await api.revokeShare(share.id);
              onRefresh();
            }}
          >
            {t.stopShare}
          </PushButton>
        </>
      )}
    </Row>
  );
}
