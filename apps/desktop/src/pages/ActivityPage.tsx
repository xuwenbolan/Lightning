import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import {
  ArrowDownLeft,
  ArrowUpRight,
  CheckCircle2,
  CircleMinus,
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
import { RouteChip } from "@/components/ui/RouteChip";
import { FileThumb } from "@/components/FileThumb";
import {
  groupActivity,
  outcomeOf,
  RECENT_PAGE,
  retryFor,
  rowAction,
  transfersTabCount,
  type Retry,
} from "@/lib/activity";
import { announce } from "@/lib/announce";
import { copyText } from "@/lib/copy";
import {
  fileGoneError,
  transferProblem,
  toProblem,
  type ErrorAction,
  type Problem,
  type SettingsTarget,
} from "@/lib/errors";
import { useAction } from "@/lib/hooks";
import {
  cancelledText,
  progressView,
  throttleText,
  TransferClock,
  type Throttled,
} from "@/lib/progress";
import {
  api,
  isTauri,
  type IncomingOffer,
  type OutgoingOffer,
  type ShareRecord,
  type TransferProgressEvent,
  type TrustedDevice,
} from "@/lib/tauri";
import { dictionaries, fmt, plural, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { fileIcon, hasPassword, relativeTime, revealLabel } from "@/lib/present";
import { canStillStop, isSharing, remoteCopyLeft, splitShares } from "@/lib/shares";
import { formatBytes, isMac, isMod } from "@/lib/utils";
import type { TransferSession } from "@/state/transfer";
import { transferForOffer } from "@/state/requests-model";
import { useRequests } from "@/state/requests";
import { IgnoredRequests, OutgoingRow, RequestRow, type RowPeer } from "./activity/RequestSlots";

const PANEL_ID = "activity-panel";
/** How long a row a notification pointed at stays highlighted. */
const HIGHLIGHT_MS = 1200;

/** Since when each running transfer has been moving; kept across visits to other pages. */
const clock = new TransferClock();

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

/** A row a notification asked to show (`lightning://navigate`); `seq` tells two asks apart. */
export interface ActivityHighlight {
  transferIds: string[];
  offerId?: string | null;
  seq: number;
}

/** What the rows can ask of the window around the page. */
interface RowContext {
  t: Dictionary;
  locale: SupportedLocale;
  incoming: IncomingOffer[];
  retryLinks: ReadonlyMap<string, string>;
  onRetryLink: (taskId: string) => void;
  onOpenSettings: (target: SettingsTarget) => void;
  onAddDevice: () => void;
  /** Put a link into the Receive form (to type its password). */
  onReceiveLink: (link: string) => void;
  /** Show the request with this id (a send that became one). */
  onShowRequest: (offerId: string) => void;
}

export function ActivityPage({
  locale,
  platform,
  shares,
  transfers,
  incoming,
  outgoing,
  slowRelay,
  devices,
  session,
  highlight,
  onShareStopped,
  onSharesRemoved,
  onTransfersRemoved,
  onOpenSettings,
  onAddDevice,
  onReceiveLink,
  onSendAgain,
  onSendFiles,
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
  /** The user's devices, for the glyph of a request or a send that is about one. */
  devices: TrustedDevice[];
  /** "Send Again" on a send that expired. */
  onSendAgain: (offer: OutgoingOffer) => void;
  /** The Transfer page's session: which rows are link receives that can be tried again. */
  session: Pick<TransferSession, "retryLinks" | "retryLink">;
  /** The row a notification pointed at, to scroll to and highlight. */
  highlight?: ActivityHighlight | null;
  onShareStopped: () => void;
  /** The core removed these ended shares' records. */
  onSharesRemoved: (ids: string[]) => void;
  /** The core removed these ended transfers' records. */
  onTransfersRemoved: (taskIds: string[]) => void;
  onOpenSettings: (target: SettingsTarget) => void;
  onAddDevice: () => void;
  onReceiveLink: (link: string) => void;
  /** "Send Files…" of the empty page: pick files, then to Transfer with them. */
  onSendFiles: () => void;
}) {
  const t = dictionaries[locale];
  const center = useRequests();
  const peerOf = (offer: OutgoingOffer): RowPeer => {
    const device = offer.peer_kind === "device" && devices.find((d) => d.id === offer.peer_id);
    return device
      ? { kind: "device", name: offer.peer_name, platform: device.platform }
      : { kind: "person", name: offer.peer_name };
  };
  const [clearProblem, setClearProblem] = useState<Problem | null>(null);
  const [tab, setTab] = useState<"transfers" | "shares">("transfers");
  const [scrolled, setScrolled] = useState(false);
  const [recentLimit, setRecentLimit] = useState(RECENT_PAGE);
  /** The row shown highlighted now: a task id or an offer id. */
  const [lit, setLit] = useState<string | null>(null);
  const panel = useRef<HTMLDivElement>(null);

  const groups = groupActivity(transfers, incoming, outgoing);
  const { requests, failedRequests, ignored, sends, running, finished } = groups;
  const waiting = transfersTabCount(groups);
  // The tab is about what is being shared now; what has ended waits, folded, at its end.
  const { active: activeShares, ended: endedShares } = splitShares(shares);
  const recent = finished.slice(0, recentLimit);
  clock.keepOnly(running.map((tr) => tr.task_id));

  /** Scroll to a row by task or offer id and highlight it for a moment. */
  const showRow = (key: string) => {
    setLit(key);
    // After the render that put the row on screen (a tab switch, "Show Older").
    requestAnimationFrame(() => {
      const row = panel.current?.querySelector<HTMLElement>(
        `[data-task-id="${CSS.escape(key)}"], [data-offer-id="${CSS.escape(key)}"]`,
      );
      row?.scrollIntoView({ block: "nearest" });
    });
  };
  useEffect(() => {
    if (lit === null) return;
    const id = window.setTimeout(() => setLit(null), HIGHLIGHT_MS);
    return () => window.clearTimeout(id);
  }, [lit]);

  // A notification was clicked: its first row that is still listed.
  const handled = useRef<number | null>(null);
  useEffect(() => {
    if (!highlight || handled.current === highlight.seq) return;
    handled.current = highlight.seq;
    setTab("transfers");
    const offerShown =
      highlight.offerId &&
      [...requests, ...failedRequests, ...ignored, ...sends].some((o) => o.id === highlight.offerId);
    if (offerShown && highlight.offerId) return showRow(highlight.offerId);
    const ids = new Set(highlight.transferIds);
    const target = [...running, ...finished].find((tr) => ids.has(tr.task_id));
    if (target) {
      const index = finished.indexOf(target);
      if (index >= recentLimit) setRecentLimit(Math.ceil((index + 1) / RECENT_PAGE) * RECENT_PAGE);
      showRow(target.task_id);
    } else if (requests.length > 0) {
      // A request notification whose request is not named: the newest one.
      showRow(requests[0].id);
    }
    // Only a new ask scrolls; the lists changing under it do not.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [highlight]);

  // ↑ / ↓ move between rows; the buttons in a row are reached with Tab.
  const onPanelKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const row = e.target as HTMLElement;
    if (!row.hasAttribute("data-activity-row")) return;
    const rows = [...(panel.current?.querySelectorAll<HTMLElement>("[data-activity-row]") ?? [])];
    const next = rows[rows.indexOf(row) + (e.key === "ArrowDown" ? 1 : -1)];
    if (next) {
      e.preventDefault();
      next.focus();
      next.scrollIntoView({ block: "nearest" });
    }
  };

  const ctx: RowContext = {
    t,
    locale,
    incoming,
    retryLinks: session.retryLinks,
    onRetryLink: session.retryLink,
    onOpenSettings,
    onAddDevice,
    onReceiveLink,
    onShowRequest: showRow,
  };
  const openRequests = [...requests, ...failedRequests];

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
          ref={panel}
          role="tabpanel"
          aria-labelledby={tabId(PANEL_ID, tab)}
          className="lt-column"
          onKeyDown={tab === "transfers" ? onPanelKeyDown : undefined}
        >
          {tab === "transfers" ? (
            transfers.length === 0 && openRequests.length === 0 && ignored.length === 0 && sends.length === 0 ? (
              <EmptyState
                icon={History}
                title={t.emptyTransfers}
                description={t.emptyTransfersDesc}
              >
                <button type="button" className="lt-link" onClick={onSendFiles}>
                  {t.menuSendFiles}
                </button>
              </EmptyState>
            ) : (
              <>
                {(openRequests.length > 0 || ignored.length > 0) && (
                  <>
                    <h3 className="lt-section-title">{t.requestsTitle}</h3>
                    <Group>
                      <div role="list" aria-label={t.requestsTitle}>
                        {openRequests.map((offer) => (
                          <RequestRow
                            key={offer.id}
                            t={t}
                            locale={locale}
                            offer={offer}
                            device={devices.find((d) => d.id === offer.peer_id)}
                            highlight={lit === offer.id}
                          />
                        ))}
                      </div>
                      <IgnoredRequests
                        t={t}
                        locale={locale}
                        offers={ignored}
                        devices={devices}
                        lit={lit}
                      />
                    </Group>
                  </>
                )}
                {sends.length > 0 && (
                  <>
                    <h3 className="lt-section-title">{t.sendingTitle}</h3>
                    <Group>
                      <div role="list" aria-label={t.sendingTitle}>
                        {center &&
                          sends.map((offer) => (
                            <OutgoingRow
                              key={offer.id}
                              t={t}
                              locale={locale}
                              offer={offer}
                              peer={peerOf(offer)}
                              transfer={transferForOffer(transfers, offer, "send")}
                              center={center}
                              onSendAgain={onSendAgain}
                              activityRow
                              highlight={lit === offer.id}
                            />
                          ))}
                      </div>
                    </Group>
                  </>
                )}
                {running.length > 0 && (
                  <>
                    <h3 className="lt-section-title">{t.activityRunning}</h3>
                    <Group>
                      {running.map((tr) => (
                        <RunningRow
                          key={tr.task_id}
                          t={t}
                          tr={tr}
                          highlight={lit === tr.task_id}
                        />
                      ))}
                    </Group>
                  </>
                )}
                {finished.length > 0 && (
                  <>
                    <div className="lt-section-title lt-section-title-row">
                      <h3>{t.activityRecent}</h3>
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
                      {recent.map((tr) => (
                        <FinishedRow
                          key={tr.task_id}
                          ctx={ctx}
                          tr={tr}
                          slowRelay={slowRelay.has(tr.task_id)}
                          revealLabel={revealLabel(t, platform)}
                          highlight={lit === tr.task_id}
                          onRemoved={() => onTransfersRemoved([tr.task_id])}
                        />
                      ))}
                    </Group>
                    {finished.length > recent.length && (
                      <div className="lt-activity-more">
                        <PushButton onClick={() => setRecentLimit((n) => n + RECENT_PAGE)}>
                          {t.activityShowOlder}
                        </PushButton>
                      </div>
                    )}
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
 * word to read. Finished: "Received from Anna" / "Sent" (no peer known); otherwise the
 * direction alone, the state follows on the same line.
 */
function Direction({ t, tr }: { t: Dictionary; tr: TransferProgressEvent }) {
  const sending = tr.direction === "send";
  const Arrow = sending ? ArrowUpRight : ArrowDownLeft;
  const name = tr.peer?.name;
  const word =
    tr.state === "completed"
      ? sending
        ? name
          ? fmt(t.doneSentTo, { name })
          : t.directionSent
        : name
          ? fmt(t.doneReceivedFrom, { name })
          : t.directionReceived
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

/**
 * A receive of a compact link has no name until the share's list of contents arrives (and
 * never gets one if it fails before that).
 */
function withName(name: string, tr: TransferProgressEvent): TransferProgressEvent {
  return tr.name ? tr : { ...tr, name };
}

/** The row's own key handling: only when the row itself has focus, not one of its buttons. */
const onRow = (e: KeyboardEvent) => e.target === e.currentTarget;

function RunningRow({
  t,
  tr: row,
  highlight,
}: {
  t: Dictionary;
  tr: TransferProgressEvent;
  highlight: boolean;
}) {
  const tr = withName(t.progressUnnamed, row);
  // What `cancel_transfer` can stop: a receive, a send while its files are read, a cloud
  // upload (the core deletes what the server kept), and either direction over the LAN bridge
  // (the bridge stops the phone's upload or download and removes a partial file).
  const cancellable =
    isTauri() &&
    (tr.direction === "receive" ||
      tr.phase === "preparing" ||
      tr.channel === "open_list" ||
      tr.channel === "lan_bridge");
  // Answered false when the transfer is ending already: nothing to say then.
  const cancel = useAction(async () => {
    await api.cancelTransfer(tr.task_id);
  });
  const now = Date.now();
  const view = progressView(t, tr, clock.observe(tr, now));
  // The time left changes with every report; it is re-worded at most once a second.
  const eta = useRef<Throttled | null>(null);
  eta.current = throttleText(eta.current, view.eta, now);
  const meta = eta.current ? `${view.meta} · ${eta.current.text}` : view.meta;
  const route = view.moving || tr.state === "connecting" ? tr.channel : "unknown";
  const stop = () => {
    if (cancellable && !view.committing && !cancel.pending) void cancel.run();
  };
  return (
    <Row
      leading={<FileThumb path={tr.local_path} icon={fileIcon(tr.name)} />}
      label={tr.name}
      title={tr.name}
      tabIndex={0}
      className="lt-row-focusable"
      data-activity-row=""
      data-task-id={tr.task_id}
      data-highlight={highlight || undefined}
      onKeyDown={(e) => {
        if (onRow(e) && isMod(e) && e.key === ".") {
          e.preventDefault();
          stop();
        }
      }}
      description={
        <span className="lt-progress-block">
          <Progress value={view.value} paused={view.paused} label={tr.name} valueText={meta} />
          <span>{meta}</span>
          {(view.note || route !== "unknown") && (
            <span className="lt-progress-route">
              <RouteChip t={t} channel={route} viaProxy={tr.via_proxy} rttMs={tr.rtt_ms} />
              {view.note && <span>{view.note}</span>}
            </span>
          )}
          {cancel.problem && (
            <ErrorText t={t} problem={cancel.problem} className="lt-row-status" />
          )}
        </span>
      }
    >
      {cancellable && (
        <IconButton
          aria-label={fmt(t.cancelTransfer, { name: tr.name })}
          aria-keyshortcuts={isMac() ? "Meta+." : "Control+."}
          title={view.committing ? t.progressSavingNoCancel : t.cancel}
          disabled={cancel.pending || view.committing}
          onClick={stop}
        >
          <X className="h-3.5 w-3.5" />
        </IconButton>
      )}
    </Row>
  );
}

function FinishedRow({
  ctx,
  tr: row,
  slowRelay,
  revealLabel,
  highlight,
  onRemoved,
}: {
  ctx: RowContext;
  tr: TransferProgressEvent;
  slowRelay: boolean;
  /** Name of the "show in file manager" action. */
  revealLabel: string;
  highlight: boolean;
  /** The record was removed from Activity (the file stays). */
  onRemoved: () => void;
}) {
  const { t, locale } = ctx;
  const tr = withName(t.unnamedReceive, row);
  const outcome = outcomeOf(tr);
  const ok = outcome === "ok";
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
  const retry: Retry | null = isTauri() ? retryFor(tr, ctx.incoming, ctx.retryLinks) : null;
  const again = useAction(async () => {
    if (!retry) return;
    if (retry.kind === "accept_offer") await api.acceptOffer(retry.offerId);
    else ctx.onRetryLink(tr.task_id);
  });
  const suggested = isTauri() ? rowAction(tr) : null;
  // A password is typed in the Receive form, which needs the link again: only for a link of
  // this session.
  const action =
    suggested?.kind === "focus_password" && !ctx.retryLinks.has(tr.task_id) ? null : suggested;
  const act = useAction(async () => {
    if (action) await runAction(ctx, tr, action);
  });
  const removeLabel = fmt(t.activityDeleteRecord, { name: tr.name });
  const problem = reveal.problem ?? open.problem ?? remove.problem ?? again.problem ?? act.problem;
  const failure = transferProblem(tr);
  const meta = [
    ok || outcome === "failed" ? null : tr.state === "cancelled" ? cancelledText(t, tr) : null,
    tr.total_bytes > 0 && tr.state !== "cancelled" ? formatBytes(tr.total_bytes) : null,
    relativeTime(locale, tr.updated_at),
  ]
    .filter(Boolean)
    .join(" · ");
  const actionLabel = action ? actionText(t, action) : null;
  // ⌫ removes the record; the action keys work on the row itself.
  const onKeyDown = (e: KeyboardEvent) => {
    if (!isTauri()) return;
    if (e.key === "Delete" || (isMod(e) && e.key === "Backspace")) {
      e.preventDefault();
      void remove.run();
    } else if (onRow(e) && e.key === "Enter" && hasFile) {
      e.preventDefault();
      void open.run();
    } else if (onRow(e) && isMod(e) && !e.shiftKey && e.key.toLowerCase() === "r") {
      // Never the webview's reload, whether or not there is something to try again.
      e.preventDefault();
      if (retry) void again.run();
    }
  };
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
            tabIndex={-1}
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
          <span className="lt-finished-line">
            {/* How it ended leads the line; the trailing column is for actions only. */}
            {outcome === "ok" ? (
              <CheckCircle2 className="lt-finished-glyph lt-ok-text" aria-label={t.stateCompleted} />
            ) : outcome === "neutral" ? (
              <CircleMinus
                className="lt-finished-glyph lt-secondary"
                aria-label={tr.state === "cancelled" ? t.stateCancelled : transferStateLabel(t, tr.state)}
              />
            ) : (
              <XCircle
                className="lt-finished-glyph lt-danger-text"
                aria-label={transferStateLabel(t, tr.state)}
              />
            )}
            <span>
              {/* Cancelled and interrupted are said in the words that follow; no direction word. */}
              {outcome === "neutral" && tr.state === "cancelled" ? null : <Direction t={t} tr={tr} />}
              {outcome === "neutral" && tr.state === "cancelled" ? meta : ` · ${meta}`}
            </span>
            <RouteChip t={t} channel={tr.channel} viaProxy={tr.via_proxy} rttMs={tr.rtt_ms} />
          </span>
          {slowRelay && <span className="lt-row-status">{t.slowRelayHint}</span>}
          {tr.state === "failed" && (tr.error || tr.error_code) && (
            <ErrorText
              t={t}
              problem={failure}
              peer={tr.peer?.name}
              tone={outcome === "neutral" ? "neutral" : "danger"}
              live={false}
              className="lt-row-status"
            />
          )}
          {retry?.kind === "link" && (
            <span className="lt-row-status lt-secondary">{t.retryLinkHint}</span>
          )}
          {problem && <ErrorText t={t} problem={problem} className="lt-row-status" />}
        </>
      }
      onDoubleClick={hasFile ? () => void open.run() : undefined}
      // The row takes the keyboard focus (Tab, or a click on it) so it can be removed with
      // Delete or ⌘⌫ / Ctrl+Backspace (the keys also work from its buttons), opened with ↩ and
      // tried again with ⌘R.
      tabIndex={isTauri() ? 0 : undefined}
      className="lt-row-focusable"
      data-activity-row=""
      data-task-id={tr.task_id}
      data-highlight={highlight || undefined}
      onKeyDown={onKeyDown}
    >
      {retry && (
        <PushButton
          disabled={again.pending}
          aria-keyshortcuts={isMac() ? "Meta+R" : "Control+R"}
          onClick={() => void again.run()}
        >
          {t.errActionRetry}
        </PushButton>
      )}
      {action && actionLabel && (
        <PushButton disabled={act.pending} onClick={() => void act.run()}>
          {actionLabel}
        </PushButton>
      )}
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
          title={t.activityRemoveFromList}
          disabled={remove.pending}
          onClick={() => void remove.run()}
        >
          <Trash2 className="h-3.5 w-3.5" />
        </IconButton>
      )}
    </Row>
  );
}

/** The button text of an action. */
function actionText(t: Dictionary, action: ErrorAction): string | null {
  switch (action.kind) {
    case "retry":
      return t.errActionRetry;
    case "check_updates":
      return t.errActionCheckUpdates;
    case "open_settings":
      return t.errActionOpenSettings;
    case "change_folder":
      return t.errActionChangeFolder;
    case "add_device":
      return t.errActionAddDevice;
    case "copy_link_instead":
      return t.errActionCopyLinkInstead;
    case "show_request":
      return t.errActionShowRequest;
    case "focus_password":
      return t.errActionEnterPassword;
  }
}

/** Do what an action button of a failed row says. */
async function runAction(
  ctx: RowContext,
  tr: TransferProgressEvent,
  action: ErrorAction,
): Promise<void> {
  switch (action.kind) {
    case "check_updates":
      return ctx.onOpenSettings("updates");
    case "open_settings":
      return ctx.onOpenSettings(action.target);
    case "change_folder":
      return ctx.onOpenSettings("files");
    case "add_device":
      return ctx.onAddDevice();
    case "show_request":
      if (tr.offer_id) ctx.onShowRequest(tr.offer_id);
      return;
    case "focus_password": {
      const link = ctx.retryLinks.get(tr.task_id);
      if (link) ctx.onReceiveLink(link);
      return;
    }
    case "copy_link_instead": {
      if (!tr.offer_id) return;
      const share = await api.copyLinkInstead(tr.offer_id);
      if (await copyText(share.share_uri, { kind: "own_share_link" })) announce(ctx.t.quickCopied);
      return;
    }
    case "retry":
      return;
  }
}

/**
 * Whether the "Ended Shares" fold is open. For as long as the window lives (it is hidden,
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
          <h3 className="lt-section-title">{t.activitySharing}</h3>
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
          {/* Folded by default; Clear Ended stays at hand while it is. */}
          <div className="lt-section-title lt-section-title-row">
            <h3>
              <button
                type="button"
                className="lt-fold"
                aria-expanded={open}
                aria-controls={panel}
                onClick={() => setOpen(!open)}
              >
                {`${t.activityEnded} · ${ended.length}`}
              </button>
            </h3>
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
  const viaCloud = share.mode === "open_list_archive";
  const downloads = share.policy.max_downloads
    ? fmt(t.shareDownloadsOf, { n: share.downloads, max: share.policy.max_downloads })
    : plural(locale, t.shareDownloads, share.downloads);
  const meta = live
    ? [
        viaCloud ? t.methodCloud : t.methodDirect,
        formatBytes(share.total_bytes),
        hasPassword(share) ? t.limitsSummaryPassword : null,
        !viaCloud ? downloads : null,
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
          icon={viaCloud ? Cloud : Radio}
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
      {live && (
        <CopyButton t={t} value={share.share_uri} label={t.copyLink} kind="own_share_link" />
      )}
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
          // The cloud copy that stays behind is worth the long tooltip.
          title={copyLeft ? removeLabel : t.activityRemoveFromList}
          disabled={remove.pending}
          onClick={() => void remove.run()}
        >
          <Trash2 className="h-3.5 w-3.5" />
        </IconButton>
      )}
    </Row>
  );
}
