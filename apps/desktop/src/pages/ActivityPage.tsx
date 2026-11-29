import { useId, useState } from "react";
import {
  ArrowDownLeft,
  ArrowUpRight,
  CheckCircle2,
  ChevronRight,
  Cloud,
  FolderSearch,
  History,
  Link2,
  Radio,
  Trash2,
  X,
  XCircle,
} from "lucide-react";
import { CopyButton } from "@/components/CopyButton";
import { ErrorText } from "@/components/ErrorText";
import {
  ConfirmButton,
  EmptyState,
  Group,
  IconButton,
  Progress,
  PushButton,
  Row,
  Segmented,
  tabId,
  Toolbar,
} from "@/components/ui/primitives";
import { FileThumb } from "@/components/FileThumb";
import { announce } from "@/lib/announce";
import {
  fileGoneError,
  toErrorCode,
  transferProblem,
  toProblem,
  type Problem,
} from "@/lib/errors";
import { useAction } from "@/lib/hooks";
import {
  api,
  isTauri,
  type IncomingOffer,
  type OutgoingOffer,
  type ShareRecord,
  type TransferProgressEvent,
} from "@/lib/tauri";
import { dictionaries, fmt, plural, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import {
  channelLabel,
  fileIcon,
  hasPassword,
  relativeTime,
  revealLabel,
} from "@/lib/present";
import { canStillStop, isSharing, remoteCopyLeft, splitShares } from "@/lib/shares";
import { formatBytes, isMod } from "@/lib/utils";

const PANEL_ID = "activity-panel";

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

/** Requests the user can still say yes to (`IncomingState::can_accept`). */
const OPEN_REQUEST: IncomingOffer["state"][] = ["pending", "ignored", "failed"];
/** Sends that are still under way (not `OutgoingState::is_final`). */
const OPEN_SEND: OutgoingOffer["state"][] = ["queued", "waiting", "accepted", "failed"];

function sendStateLabel(t: Dictionary, state: OutgoingOffer["state"]): string {
  const map: Record<OutgoingOffer["state"], string> = {
    queued: t.offerQueued,
    waiting: t.offerWaiting,
    accepted: t.offerAccepted,
    failed: t.offerFailed,
    delivered: t.stateCompleted,
    refused: t.offerRefused,
    cancelled: t.stateCancelled,
    expired: t.statusExpired,
  };
  return map[state];
}

export function ActivityPage({
  locale,
  platform,
  shares,
  transfers,
  incoming,
  outgoing,
  slowRelay,
  onShareStopped,
  onSharesRemoved,
  onTransfersRemoved,
}: {
  locale: SupportedLocale;
  platform: string;
  shares: ShareRecord[];
  transfers: TransferProgressEvent[];
  /** Requests others made to this device, and this device's direct sends. */
  incoming: IncomingOffer[];
  outgoing: OutgoingOffer[];
  /** Transfers the core found to be on a slow relay, by task id. */
  slowRelay: ReadonlySet<string>;
  onShareStopped: () => void;
  /** The core removed these ended shares' records. */
  onSharesRemoved: (ids: string[]) => void;
  /** The core removed these ended transfers' records. */
  onTransfersRemoved: (taskIds: string[]) => void;
}) {
  const t = dictionaries[locale];
  const [clearProblem, setClearProblem] = useState<Problem | null>(null);
  const [tab, setTab] = useState<"transfers" | "shares">("transfers");
  const [scrolled, setScrolled] = useState(false);

  // Running transfers keep the order they started in (rows must not swap while two of them
  // report progress in turn); finished ones are listed by when they ended.
  const running = transfers.filter((tr) => RUNNING.includes(tr.state));
  const finished = transfers
    .filter((tr) => !RUNNING.includes(tr.state))
    .sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at));
  const requests = incoming.filter((offer) => OPEN_REQUEST.includes(offer.state));
  const sends = outgoing.filter((offer) => OPEN_SEND.includes(offer.state));
  const waiting = running.length + requests.length;
  // The tab is about what is being shared now; what has ended waits, folded, at its end.
  const { active: activeShares, ended: endedShares } = splitShares(shares);

  return (
    <div className="lt-page">
      <Toolbar title={t.navActivity} scrolled={scrolled} align="center">
        <Segmented
          kind="tabs"
          controls={PANEL_ID}
          label={t.navActivity}
          value={tab}
          onChange={setTab}
          options={[
            {
              value: "transfers",
              label: waiting ? `${t.tabTransfers} · ${waiting}` : t.tabTransfers,
            },
            {
              value: "shares",
              label: activeShares.length ? `${t.tabShares} · ${activeShares.length}` : t.tabShares,
            },
          ]}
        />
      </Toolbar>

      <div className="lt-scroll" onScroll={(e) => setScrolled(e.currentTarget.scrollTop > 0)}>
        <div
          id={PANEL_ID}
          role="tabpanel"
          aria-labelledby={tabId(PANEL_ID, tab)}
          className="lt-column"
        >
          {tab === "transfers" ? (
            transfers.length === 0 && requests.length === 0 && sends.length === 0 ? (
              <EmptyState
                icon={History}
                title={t.emptyTransfers}
                description={t.emptyTransfersDesc}
              />
            ) : (
              <>
                {requests.length > 0 && (
                  <>
                    <div className="lt-caption">{t.requestsTitle}</div>
                    <Group>
                      {requests.map((offer) => (
                        <RequestRow key={offer.id} t={t} offer={offer} />
                      ))}
                    </Group>
                  </>
                )}
                {sends.length > 0 && (
                  <>
                    <div className="lt-caption">{t.sendingTitle}</div>
                    <Group>
                      {sends.map((offer) => (
                        <SendRow key={offer.id} t={t} offer={offer} />
                      ))}
                    </Group>
                  </>
                )}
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
                    <div className="lt-caption lt-caption-row">
                      <span>{t.activityRecent}</span>
                      {isTauri() && (
                        <span title={t.activityClearHint}>
                          <ConfirmButton
                            label={t.activityClearFinished}
                            cancelLabel={t.activityClearKeep}
                            confirmLabel={t.activityConfirmClear}
                            onConfirm={async () => {
                              setClearProblem(null);
                              try {
                                const removed = await api.clearFinishedTransfers();
                                onTransfersRemoved(removed);
                                announce(fmt(t.activityCleared, { n: removed.length }));
                              } catch (error) {
                                setClearProblem(toProblem(error));
                              }
                            }}
                          />
                        </span>
                      )}
                    </div>
                    {clearProblem && <ErrorText t={t} problem={clearProblem} />}
                    <Group>
                      {finished.map((tr) => (
                        <FinishedRow
                          key={tr.task_id}
                          t={t}
                          locale={locale}
                          tr={tr}
                          slowRelay={slowRelay.has(tr.task_id)}
                          revealLabel={revealLabel(t, platform)}
                          onRemoved={() => onTransfersRemoved([tr.task_id])}
                        />
                      ))}
                    </Group>
                  </>
                )}
              </>
            )
          ) : (
            <SharesTab
              t={t}
              locale={locale}
              revealLabel={revealLabel(t, platform)}
              active={activeShares}
              ended={endedShares}
              onStopped={onShareStopped}
              onRemoved={onSharesRemoved}
            />
          )}
        </div>
      </div>
    </div>
  );
}

/**
 * Which way a transfer goes, as the first thing on its detail line: an arrow to scan by and a
 * word to read, so sent and received are told apart without hunting for a glyph. The word
 * only claims what is true: "sent" / "received" once completed, "sending" / "receiving" while
 * data is moving; in every other state (waiting, connecting, failed, cancelled) the transfer
 * is named by its direction alone and the state follows on the same line.
 */
function Direction({ t, tr }: { t: Dictionary; tr: TransferProgressEvent }) {
  const sending = tr.direction === "send";
  const Arrow = sending ? ArrowUpRight : ArrowDownLeft;
  const word =
    tr.state === "completed"
      ? sending
        ? t.directionSent
        : t.directionReceived
      : tr.state === "transferring"
        ? sending
          ? t.directionSending
          : t.directionReceiving
        : sending
          ? t.directionOutgoing
          : t.directionIncoming;
  return (
    <span className="lt-direction">
      <Arrow aria-hidden strokeWidth={2} />
      {word}
    </span>
  );
}

/** Something someone offered to send here: what it is, who it is from, take it or not. */
function RequestRow({ t, offer }: { t: Dictionary; offer: IncomingOffer }) {
  const accept = useAction(async () => {
    await api.acceptOffer(offer.id);
  });
  const ignore = useAction(async () => {
    await api.ignoreOffer(offer.id);
  });
  const { summary } = offer;
  const failed = offer.state === "failed" && offer.error_code;
  const meta = [
    fmt(t.requestFrom, { name: offer.shown_name }),
    // The sender's word for what it holds; the content is checked against it on download.
    summary.total_bytes > 0 ? formatBytes(summary.total_bytes) : null,
    offer.not_in_people ? t.requestNotInPeople : null,
    offer.state === "ignored" ? t.requestIgnored : null,
  ]
    .filter(Boolean)
    .join(" · ");
  const problem = accept.problem ?? ignore.problem;
  return (
    <Row
      leading={<FileThumb path={null} icon={fileIcon(summary.name, summary.is_dir)} />}
      label={summary.name}
      title={summary.name}
      description={
        <>
          {meta}
          {failed && (
            <ErrorText
              t={t}
              problem={{ code: toErrorCode(offer.error_code), detail: "" }}
              live={false}
              className="lt-row-status"
            />
          )}
          {problem && <ErrorText t={t} problem={problem} className="lt-row-status" />}
        </>
      }
    >
      {offer.state === "pending" && (
        <PushButton disabled={ignore.pending || accept.pending} onClick={() => ignore.run()}>
          {t.requestIgnore}
        </PushButton>
      )}
      <PushButton
        variant="primary"
        disabled={accept.pending || ignore.pending}
        onClick={() => accept.run()}
      >
        {t.requestAccept}
      </PushButton>
    </Row>
  );
}

/** A direct send that has not reached its end yet. */
function SendRow({ t, offer }: { t: Dictionary; offer: OutgoingOffer }) {
  const [problem, setProblem] = useState<Problem | null>(null);
  const meta = [
    fmt(t.sendTo, { name: offer.peer_name }),
    sendStateLabel(t, offer.state),
    offer.total_bytes > 0 ? formatBytes(offer.total_bytes) : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Row
      leading={<FileThumb path={offer.local_path} icon={fileIcon(offer.name)} />}
      label={offer.name}
      title={offer.name}
      description={
        <>
          <span className="lt-direction">
            <ArrowUpRight aria-hidden strokeWidth={2} />
            {meta}
          </span>
          {offer.state === "failed" && offer.error_code && (
            <ErrorText
              t={t}
              problem={{ code: toErrorCode(offer.error_code), detail: "" }}
              live={false}
              className="lt-row-status"
            />
          )}
          {problem && <ErrorText t={t} problem={problem} className="lt-row-status" />}
        </>
      }
    >
      <ConfirmButton
        label={t.cancelSend}
        cancelLabel={t.pairKeep}
        confirmLabel={t.confirmCancelSend}
        onConfirm={async () => {
          setProblem(null);
          try {
            await api.cancelOffer(offer.id);
          } catch (error) {
            setProblem(toProblem(error));
          }
        }}
      />
    </Row>
  );
}

/**
 * A receive of a compact link has no name until the share's list of contents arrives (and
 * never gets one if it fails before that).
 */
function withName(t: Dictionary, tr: TransferProgressEvent): TransferProgressEvent {
  return tr.name ? tr : { ...tr, name: t.unnamedReceive };
}

function RunningRow({ t, tr: row }: { t: Dictionary; tr: TransferProgressEvent }) {
  const tr = withName(t, row);
  // What `cancel_transfer` can stop: a receive, a send while its files are read, an
  // OpenList upload (the core deletes what the server kept), and either direction over the
  // LAN bridge (the bridge stops the phone's upload or download and removes a partial file).
  const cancellable =
    tr.direction === "receive" ||
    tr.phase === "preparing" ||
    tr.channel === "open_list" ||
    tr.channel === "lan_bridge";
  const cancel = useAction(async () => {
    await api.cancelTransfer(tr.task_id);
  });
  const fraction = tr.total_bytes > 0 ? tr.bytes_done / tr.total_bytes : undefined;
  const sized = tr.total_bytes > 0;
  const meta = [
    // The byte count speaks for a transfer that is moving; any other state is spelled out.
    sized && tr.state === "transferring" ? null : transferStateLabel(t, tr.state),
    sized ? `${formatBytes(tr.bytes_done)} / ${formatBytes(tr.total_bytes)}` : null,
    tr.speed_bps > 0 ? `${formatBytes(tr.speed_bps)}/s` : null,
    tr.channel !== "unknown" ? channelLabel(t, tr.channel) : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Row
      leading={<FileThumb path={tr.local_path} icon={fileIcon(tr.name)} />}
      label={tr.name}
      title={tr.name}
      description={
        <span className="lt-progress-block">
          {/* Moving or paused, the bar shows how far it got; before that it only says "busy". */}
          <Progress
            value={tr.state === "transferring" || tr.state === "paused" ? fraction : undefined}
            label={tr.name}
          />
          <span>
            <Direction t={t} tr={tr} /> · {meta}
          </span>
          {cancel.problem && (
            <ErrorText t={t} problem={cancel.problem} className="lt-row-status" />
          )}
        </span>
      }
    >
      {cancellable && isTauri() && (
        <IconButton
          aria-label={fmt(t.stopTransfer, { name: tr.name })}
          title={fmt(t.stopTransfer, { name: tr.name })}
          disabled={cancel.pending}
          onClick={() => void cancel.run()}
        >
          <X className="h-3.5 w-3.5" />
        </IconButton>
      )}
    </Row>
  );
}

function FinishedRow({
  t,
  locale,
  tr: row,
  slowRelay,
  revealLabel,
  onRemoved,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  tr: TransferProgressEvent;
  slowRelay: boolean;
  /** Name of the "show in file manager" action. */
  revealLabel: string;
  /** The record was removed from Activity (the file stays). */
  onRemoved: () => void;
}) {
  const tr = withName(t, row);
  const ok = tr.state === "completed";
  // Rust finds the file by the transfer's id; a record without a local path (still running,
  // failed, an old record, a file sent from elsewhere) has nothing to show.
  const hasFile = ok && !!tr.local_path && isTauri();
  const reveal = useAction(async () => {
    try {
      await api.revealTransfer(tr.task_id);
    } catch (error) {
      throw fileGoneError(error);
    }
  });
  const open = useAction(async () => {
    try {
      // Programs, scripts and unknown types are revealed instead of run: say so, since the
      // user asked for something else.
      if ((await api.openTransfer(tr.task_id)) === "revealed") announce(t.openRevealedInstead);
    } catch (error) {
      throw fileGoneError(error);
    }
  });
  // Only the record goes; a received file stays where it was saved.
  const remove = useAction(async () => {
    await api.deleteTransfer(tr.task_id);
    onRemoved();
  });
  const removeLabel = fmt(t.activityDeleteRecord, { name: tr.name });
  const problem = reveal.problem ?? open.problem ?? remove.problem;
  const meta = [
    ok ? null : transferStateLabel(t, tr.state),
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
        hasFile ? (
          <button
            type="button"
            className="lt-row-open"
            title={fmt(t.openFile, { name: tr.name })}
            disabled={open.pending}
            onClick={() => {
              reveal.clearProblem();
              void open.run();
            }}
          >
            {tr.name}
          </button>
        ) : (
          tr.name
        )
      }
      title={hasFile ? undefined : tr.name}
      description={
        <>
          <Direction t={t} tr={tr} /> · {meta}
          {slowRelay && <span className="lt-row-status">{t.slowRelayHint}</span>}
          {tr.state === "failed" && (tr.error || tr.error_code) && (
            <ErrorText
              t={t}
              problem={transferProblem(tr)}
              live={false}
              className="lt-row-status"
            />
          )}
          {problem && <ErrorText t={t} problem={problem} className="lt-row-status" />}
        </>
      }
      onDoubleClick={hasFile ? () => void open.run() : undefined}
      // The row takes the keyboard focus (Tab, or a click on it) so it can be removed with
      // Delete or ⌘⌫ / Ctrl+Backspace; the keys also work from its buttons.
      tabIndex={isTauri() ? 0 : undefined}
      className="lt-row-focusable"
      onKeyDown={
        isTauri()
          ? (e) => {
              if (e.key === "Delete" || (isMod(e) && e.key === "Backspace")) {
                e.preventDefault();
                void remove.run();
              }
            }
          : undefined
      }
    >
      {hasFile && (
        <IconButton
          aria-label={revealLabel}
          title={revealLabel}
          disabled={reveal.pending}
          onClick={() => {
            open.clearProblem();
            void reveal.run();
          }}
        >
          <FolderSearch className="h-3.5 w-3.5" />
        </IconButton>
      )}
      {isTauri() && (
        <IconButton
          aria-label={removeLabel}
          title={removeLabel}
          disabled={remove.pending}
          onClick={() => void remove.run()}
        >
          <Trash2 className="h-3.5 w-3.5" />
        </IconButton>
      )}
      {ok ? (
        <CheckCircle2 className="lt-ok-text h-4 w-4" aria-label={t.stateCompleted} />
      ) : (
        <XCircle className="lt-danger-text h-4 w-4" aria-label={transferStateLabel(t, tr.state)} />
      )}
    </Row>
  );
}

/**
 * Whether the "Ended Shares" section is open. For as long as the window lives (it is hidden,
 * never closed), so it stays as the user left it when they come back to the tab.
 */
let endedSharesOpen = false;

function SharesTab({
  t,
  locale,
  revealLabel,
  active,
  ended,
  onStopped,
  onRemoved,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  revealLabel: string;
  active: ShareRecord[];
  ended: ShareRecord[];
  onStopped: () => void;
  onRemoved: (ids: string[]) => void;
}) {
  const [open, setOpenState] = useState(endedSharesOpen);
  const [clearProblem, setClearProblem] = useState<Problem | null>(null);
  const panel = useId();
  function setOpen(next: boolean) {
    endedSharesOpen = next;
    setOpenState(next);
  }
  return (
    <>
      {active.length === 0 ? (
        <EmptyState
          icon={Link2}
          title={ended.length > 0 ? t.emptyActiveSharesTitle : t.emptySharesTitle}
          description={ended.length > 0 ? t.emptySharesEndedBelow : t.emptyShares}
        />
      ) : (
        <>
          <div className="lt-caption">{t.activitySharing}</div>
          <Group>
            {active.map((s) => (
              <ShareRow
                key={s.id}
                t={t}
                locale={locale}
                share={s}
                revealLabel={revealLabel}
                onStopped={onStopped}
                onRemoved={() => onRemoved([s.id])}
              />
            ))}
          </Group>
        </>
      )}
      {ended.length > 0 && (
        <>
          <div className="lt-caption lt-caption-row">
            <button
              type="button"
              className="lt-link lt-caption-toggle"
              aria-expanded={open}
              aria-controls={panel}
              onClick={() => setOpen(!open)}
            >
              {`${t.activityEnded} · ${ended.length}`}
              <ChevronRight className="lt-chevron" strokeWidth={2.25} aria-hidden />
            </button>
            {isTauri() && (
              <span
                title={
                  ended.some(remoteCopyLeft)
                    ? t.activityClearEndedHintRemote
                    : t.activityClearEndedHint
                }
              >
                <ConfirmButton
                  label={t.activityClearEnded}
                  cancelLabel={t.activityClearKeep}
                  confirmLabel={t.activityConfirmClear}
                  onConfirm={async () => {
                    setClearProblem(null);
                    try {
                      const removed = await api.clearEndedShares();
                      onRemoved(removed);
                      announce(fmt(t.activityClearedShares, { n: removed.length }));
                    } catch (error) {
                      setClearProblem(toProblem(error));
                    }
                  }}
                />
              </span>
            )}
          </div>
          {clearProblem && <ErrorText t={t} problem={clearProblem} />}
          {open && (
            <div id={panel} className="lt-appear">
              <Group>
                {ended.map((s) => (
                  <ShareRow
                    key={s.id}
                    t={t}
                    locale={locale}
                    share={s}
                    revealLabel={revealLabel}
                    onStopped={onStopped}
                    onRemoved={() => onRemoved([s.id])}
                  />
                ))}
              </Group>
            </div>
          )}
        </>
      )}
    </>
  );
}

function ShareRow({
  t,
  locale,
  share,
  revealLabel,
  onStopped,
  onRemoved,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  share: ShareRecord;
  revealLabel: string;
  onStopped: () => void;
  /** The ended share's record was removed (its files stay). */
  onRemoved: () => void;
}) {
  const [stopProblem, setStopProblem] = useState<Problem | null>(null);
  const reveal = useAction(async () => {
    try {
      await api.revealShare(share.id);
    } catch (error) {
      throw fileGoneError(error);
    }
  });
  // A share whose time has passed is over, even in the minute before the core sweeps it.
  const live = isSharing(share);
  // Only the record goes; the shared files stay where they are.
  const remove = useAction(async () => {
    await api.deleteShareRecord(share.id);
    onRemoved();
  });
  const copyLeft = remoteCopyLeft(share);
  const removeLabel = fmt(copyLeft ? t.shareDeleteRecordRemote : t.shareDeleteRecord, {
    name: share.name,
  });
  const viaOpenList = share.mode === "open_list_archive";
  const downloads = share.policy.max_downloads
    ? fmt(t.shareDownloadsOf, { n: share.downloads, max: share.policy.max_downloads })
    : plural(locale, t.shareDownloads, share.downloads);
  const meta = live
    ? [
        viaOpenList ? t.methodOpenList : t.methodDirect,
        formatBytes(share.total_bytes),
        hasPassword(share) ? t.limitsSummaryPassword : null,
        !viaOpenList ? downloads : null,
        share.policy.expires_at
          ? fmt(t.shareExpiresRel, { t: relativeTime(locale, share.policy.expires_at) })
          : t.limitsSummaryNever,
      ]
    : [
        // Past its time but not swept yet: expired, not "active".
        share.status === "active" ? t.statusExpired : shareStatusLabel(t, share.status),
        formatBytes(share.total_bytes),
        relativeTime(locale, share.created_at),
        copyLeft ? t.shareRemoteCopyLeft : null,
      ];
  const problem = stopProblem ?? reveal.problem ?? remove.problem;

  return (
    <Row
      leading={
        <FileThumb
          path={share.source_paths.length === 1 ? share.source_paths[0] : null}
          icon={viaOpenList ? Cloud : Radio}
        />
      }
      label={<span className={live ? undefined : "lt-secondary"}>{share.name}</span>}
      title={share.name}
      description={
        <>
          {meta.filter(Boolean).join(" · ")}
          {problem && <ErrorText t={t} problem={problem} className="lt-row-status" />}
        </>
      }
      // An ended share's row takes the keyboard focus (Tab, or a click on it) so its record
      // can be removed with Delete or ⌘⌫ / Ctrl+Backspace; the keys also work from its buttons.
      tabIndex={!live && isTauri() ? 0 : undefined}
      className={!live ? "lt-row-focusable" : undefined}
      onKeyDown={
        !live && isTauri()
          ? (e) => {
              if (e.key === "Delete" || (isMod(e) && e.key === "Backspace")) {
                e.preventDefault();
                void remove.run();
              }
            }
          : undefined
      }
    >
      {isTauri() && share.source_paths.length > 0 && (
        <IconButton
          aria-label={revealLabel}
          title={revealLabel}
          disabled={reveal.pending}
          onClick={() => void reveal.run()}
        >
          <FolderSearch className="h-3.5 w-3.5" />
        </IconButton>
      )}
      {live && <CopyButton t={t} value={share.share_uri} label={t.copyLink} />}
      {/* A used-up link may still be serving its last download: it can be cut off. */}
      {(live || canStillStop(share)) && (
        <ConfirmButton
          label={t.stopShare}
          cancelLabel={t.cancel}
          confirmLabel={t.confirmStopShare}
          onConfirm={async () => {
            setStopProblem(null);
            try {
              await api.revokeShare(share.id);
              onStopped();
            } catch (e) {
              setStopProblem(toProblem(e));
            }
          }}
        />
      )}
      {!live && isTauri() && (
        <IconButton
          aria-label={removeLabel}
          title={removeLabel}
          disabled={remove.pending}
          onClick={() => void remove.run()}
        >
          <Trash2 className="h-3.5 w-3.5" />
        </IconButton>
      )}
    </Row>
  );
}
