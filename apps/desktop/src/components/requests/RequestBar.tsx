import { useEffect, useRef, useState } from "react";
import { Check, ChevronLeft, ChevronRight, Loader2, X } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { Avatar } from "@/components/ui/Avatar";
import { IconButton, IconTile, Progress, PushButton } from "@/components/ui/primitives";
import { RouteChip } from "@/components/ui/RouteChip";
import { announce } from "@/lib/announce";
import { errorAction, localProblem, toErrorCode } from "@/lib/errors";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { baseName } from "@/lib/paths";
import { platformIcon, revealLabel } from "@/lib/present";
import { groupedDeviceId } from "@/lib/people";
import { expiryText, summaryText, summaryTitle } from "@/lib/summary";
import type { Contact, IncomingOffer, TransferProgressEvent, TrustedDevice } from "@/lib/tauri";
import { api } from "@/lib/tauri";
import { formatBytes, isMod, shortcut } from "@/lib/utils";
import { useNow, type RequestCenter } from "@/state/requests";
import { fmtNodes } from "./fmtNodes";
import { useRate } from "./useRate";
import {
  focusTarget,
  fraction,
  LINGER_MS,
  overAutoLimit,
  pagedRequest,
  percentOf,
  resolveSlot,
  transferForOffer,
  type Slot,
} from "@/state/requests-model";

/** The sender of a request as this device knows them. */
export function requestSender(
  offer: IncomingOffer,
  devices: readonly TrustedDevice[],
  contacts: readonly Contact[],
): { device?: TrustedDevice; contact?: Contact } {
  return offer.peer_kind === "device"
    ? { device: devices.find((d) => d.id === offer.peer_id) }
    : { contact: contacts.find((c) => c.id === offer.peer_id) };
}

/** The sender's mark: a monogram for a person, the platform glyph for one of the user's devices. */
export function SenderMark({
  offer,
  device,
  size = 32,
}: {
  offer: IncomingOffer;
  device?: TrustedDevice;
  size?: 24 | 32 | 48;
}) {
  if (offer.peer_kind === "device") {
    return <IconTile icon={platformIcon(device?.platform ?? "unknown")} size={size === 48 ? "lg" : "md"} />;
  }
  return <Avatar name={offer.shown_name} size={size} suggested={offer.not_in_people} />;
}

/**
 * Requests waiting for the user, in the main window above every page (design-w2 3.1): one at
 * a time, newest first, with a pager when there are more. A request that arrives while
 * another is on screen does not replace it. After Accept the bar follows that request while it
 * is received, says where it was saved, and makes room for the next one. It never takes focus
 * by itself: ⇧⌘R (or a notification) brings focus here.
 */
export function RequestBar({
  t,
  locale,
  platform,
  incoming,
  transfers,
  devices,
  contacts,
  downloadDir,
  autoAcceptMaxBytes,
  center,
  onShowActivity,
  onChangeFolder,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  /** The bootstrap state's platform, for "Show in Finder" / "Show in Explorer". */
  platform: string;
  incoming: readonly IncomingOffer[];
  transfers: readonly TransferProgressEvent[];
  devices: readonly TrustedDevice[];
  contacts: readonly Contact[];
  downloadDir: string;
  autoAcceptMaxBytes: number;
  center: RequestCenter;
  onShowActivity: () => void;
  /** To Settings › Receiving, for a receive that failed on the folder (full, not writable). */
  onChangeFolder: () => void;
}) {
  const now = useNow(10_000);
  const [done, setDone] = useState<ReadonlySet<string>>(new Set());
  const [paused, setPaused] = useState(false);
  const bar = useRef<HTMLDivElement>(null);
  const primary = useRef<HTMLButtonElement>(null);
  const details = useRef<HTMLButtonElement>(null);
  const returnFocus = useRef<HTMLElement | null>(null);

  const slot = resolveSlot(incoming, center.focusId, done, now);
  // Kept while the bar leaves, so its content does not vanish before it has closed.
  const last = useRef<Slot | null>(slot);
  if (slot) last.current = slot;
  const shown = slot ?? last.current;

  const finish = (id: string) => {
    setDone((ids) => new Set(ids).add(id));
    if (center.focusId === id) center.setFocusId(null);
  };

  // An ended request stays for a moment, longer while the pointer or focus is on the bar.
  const linger = slot ? LINGER_MS[slot.phase] : undefined;
  const lingering = slot && linger ? slot.offer.id : null;
  useEffect(() => {
    if (!lingering || paused || !linger) return;
    const id = window.setTimeout(() => finish(lingering), linger);
    return () => window.clearTimeout(id);
  }, [lingering, paused, linger]);

  // ⇧⌘R or a clicked notification: focus the request's default button.
  const tick = center.focusRequestTick;
  useEffect(() => {
    if (tick === 0) return;
    const active = document.activeElement;
    if (active instanceof HTMLElement && !bar.current?.contains(active)) returnFocus.current = active;
    const where = focusTarget(slot, center.focusRequestId);
    const target = where === "details" ? details.current : where === "accept" ? primary.current : null;
    if (target) target.focus();
    else announce(t.reqNone);
    // Only on a new request for focus, not whenever the slot changes.
  }, [tick]);

  if (!shown) return null;
  const { offer, phase } = shown;
  const { device, contact } = requestSender(offer, devices, contacts);
  const name = offer.shown_name;
  const summary = summaryText(t, locale, offer.summary);
  const size = formatBytes(offer.summary.total_bytes);
  const busy = center.busy[offer.id];
  const problem = center.problems[offer.id];
  const transfer =
    phase === "pending" ? undefined : transferForOffer(transfers, offer, "receive");
  const pendingCount = shown.count;
  const autoAccepts = device ? device.auto_accept_files : !!contact?.auto_accept;

  const page = (delta: number) => {
    const next = pagedRequest(center.pending, offer.id, delta);
    if (next) center.setFocusId(next);
  };
  const leave = () => {
    const back = returnFocus.current;
    returnFocus.current = null;
    if (back?.isConnected) back.focus();
    else document.querySelector<HTMLElement>("main .lt-title")?.focus();
  };

  function onKeyDown(e: React.KeyboardEvent) {
    if (phase !== "pending") {
      if (e.key === "Escape") leave();
      return;
    }
    const mod = isMod(e) && !e.altKey;
    if (mod && !e.shiftKey && (e.key === "Backspace" || e.key === "Delete")) {
      void center.ignore(offer);
    } else if (mod && !e.shiftKey && e.key.toLowerCase() === "i") {
      center.openDetails(offer.id, { instant: true });
    } else if (mod && e.key === "[") {
      page(-1);
    } else if (mod && e.key === "]") {
      page(1);
    } else if (e.key === "Escape") {
      leave();
    } else return;
    e.preventDefault();
    e.stopPropagation();
  }

  // Line 2: who it is (when that needs saying), then when it expires.
  const who: React.ReactNode[] = [];
  if (offer.peer_kind === "device") who.push(t.reqYourDevice);
  if (offer.not_in_people) {
    who.push(
      <span key="id">
        {t.reqNotInPeopleId}{" "}
        <span className="lt-mono" title={offer.node_id}>
          {groupedDeviceId(offer.node_id, 2)}
        </span>
      </span>,
    );
  }
  const tooLarge = overAutoLimit(offer, autoAccepts, autoAcceptMaxBytes);
  const expiry = expiryText(t, locale, offer.expires_at, now);

  let body: React.ReactNode;
  let actions: React.ReactNode;
  const dis = busy ? true : undefined;
  if (phase === "pending") {
    body = (
      <>
        <button
          type="button"
          className="lt-request-line"
          tabIndex={-1}
          title={summaryTitle(offer.summary)}
          onClick={() => center.openDetails(offer.id)}
        >
          {fmtNodes(
            t.reqWantsToSend,
            { name: <span className="lt-request-name">{name}</span>, summary, size },
            { name },
          )}
        </button>
        <div className="lt-request-sub">
          <span className="lt-request-who">
            {offer.name_conflict ? (
              <span className="lt-danger-text">{fmt(t.reqNameConflict, { name })}</span>
            ) : (
              [...who, tooLarge ? fmt(t.reqTooLarge, { limit: formatBytes(autoAcceptMaxBytes) }) : null, expiry]
                .filter(Boolean)
                .flatMap((part, i) => (i === 0 ? [part] : [" · ", part]))
            )}
          </span>
          {problem && <ErrorText t={t} problem={problem} />}
        </div>
      </>
    );
    actions = (
      <>
        {pendingCount > 1 && (
          <span className="lt-request-pager">
            <IconButton
              aria-label={t.reqPrev}
              title={t.reqPrev}
              aria-keyshortcuts={keys("[")}
              onClick={() => page(-1)}
            >
              <ChevronLeft className="h-3.5 w-3.5" />
            </IconButton>
            <span className="lt-tabular">
              {fmt(t.reqPager, { i: Math.max(0, shown.index) + 1, n: pendingCount })}
            </span>
            <IconButton
              aria-label={t.reqNext}
              title={t.reqNext}
              aria-keyshortcuts={keys("]")}
              onClick={() => page(1)}
            >
              <ChevronRight className="h-3.5 w-3.5" />
            </IconButton>
          </span>
        )}
        <PushButton
          ref={details}
          aria-label={fmt(t.reqDetailsNamed, { name })}
          aria-keyshortcuts={keys("I")}
          title={shortcut("I")}
          aria-disabled={dis}
          onClick={() => center.openDetails(offer.id)}
        >
          {t.reqDetails}
        </PushButton>
        <PushButton
          aria-keyshortcuts={keys("Backspace")}
          title={shortcut("Backspace")}
          aria-disabled={dis}
          onClick={() => !busy && void center.ignore(offer)}
        >
          {t.requestIgnore}
        </PushButton>
        <PushButton
          ref={primary}
          variant={offer.name_conflict ? "default" : "primary"}
          aria-keyshortcuts="Enter"
          aria-disabled={dis}
          onClick={() => !busy && void center.accept(offer)}
        >
          {busy === "accept" && <Loader2 className="lt-spin" aria-hidden />}
          {t.requestAccept}
        </PushButton>
      </>
    );
  } else if (phase === "receiving") {
    body = <ReceivingLine t={t} name={name} transfer={transfer} />;
    actions = (
      <>
        <PushButton onClick={onShowActivity}>{t.reqShowInActivity}</PushButton>
        {/* Only a row that names this request: one matched by sender and time could be
            another receive from them. */}
        {transfer && transfer.offer_id === offer.id && (
          <IconButton
            aria-label={fmt(t.reqCancelReceive, { name })}
            title={t.cancel}
            onClick={() => void api.cancelTransfer(transfer.task_id).catch(() => {})}
          >
            <X className="h-3.5 w-3.5" />
          </IconButton>
        )}
      </>
    );
  } else if (phase === "completed") {
    body = (
      <span className="lt-request-done">
        <Check className="lt-ok-text" strokeWidth={2.5} aria-hidden />
        {fmt(t.reqSaved, { summary, folder: baseName(downloadDir) })}
      </span>
    );
    actions = transfer && (
      <PushButton onClick={() => void api.revealTransfer(transfer.task_id).catch(() => {})}>
        {revealLabel(t, platform)}
      </PushButton>
    );
  } else if (phase === "failed") {
    // What it was first, then why it failed; the way out fits the failure (a full disk is
    // not helped by trying again).
    const failure = problem ?? localProblem(toErrorCode(offer.error_code));
    const folder = errorAction(failure.code)?.kind === "change_folder";
    body = (
      <>
        <span className="lt-request-line" title={summaryTitle(offer.summary)}>
          {fmt(t.reqReceiveFailed, { name, summary })}
        </span>
        <div className="lt-request-sub">
          <ErrorText t={t} problem={failure} peer={name} />
        </div>
      </>
    );
    actions = (
      <>
        <PushButton onClick={() => finish(offer.id)}>{t.reqDismiss}</PushButton>
        {folder ? (
          <PushButton variant="primary" onClick={onChangeFolder}>
            {t.errActionChangeFolder}
          </PushButton>
        ) : (
          <PushButton
            variant="primary"
            aria-disabled={dis}
            onClick={() => !busy && void center.accept(offer)}
          >
            {t.tryAgain}
          </PushButton>
        )}
      </>
    );
  } else {
    body = (
      <span>{phase === "cancelled" ? fmt(t.reqCancelledBySender, { name }) : t.reqExpired}</span>
    );
    actions = null;
  }

  return (
    <div className="lt-request-wrap" data-open={slot !== null || undefined}>
      <div
        ref={bar}
        className="lt-request-bar"
        role="region"
        aria-label={t.reqBarLabel}
        onKeyDown={onKeyDown}
        onPointerEnter={() => setPaused(true)}
        onPointerLeave={() => setPaused(false)}
        onFocus={() => setPaused(true)}
        onBlur={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setPaused(false);
        }}
      >
        {/* A new request (or a new phase) crossfades in; the key restarts it. */}
        <div className="lt-request-inner" key={`${offer.id}:${phase}`}>
          <SenderMark offer={offer} device={device} />
          <div className="lt-request-main">{body}</div>
          <div className="lt-request-actions">{actions}</div>
        </div>
      </div>
    </div>
  );
}

const keys = (key: string) =>
  `${document.documentElement.dataset.platform === "macos" ? "Meta" : "Control"}+${key}`;

/** A request being received: the bar, the percentage, speed and time left, and the route. */
function ReceivingLine({
  t,
  name,
  transfer,
}: {
  t: Dictionary;
  name: string;
  transfer: TransferProgressEvent | undefined;
}) {
  const value = fraction(transfer);
  const rate = useRate(t, transfer);
  const line = [value === undefined ? null : `${percentOf(value)}%`, rate.speed, rate.eta]
    .filter(Boolean)
    .join(" · ");
  return (
    <div className="lt-request-progress">
      <span>{fmt(t.reqReceiving, { name })}</span>
      <Progress value={value} label={fmt(t.reqReceiving, { name })} valueText={line || undefined} />
      {line && <span className="lt-secondary lt-tabular">{line}</span>}
      {transfer && (
        <RouteChip t={t} channel={transfer.channel} viaProxy={transfer.via_proxy} rttMs={transfer.rtt_ms} />
      )}
    </div>
  );
}
