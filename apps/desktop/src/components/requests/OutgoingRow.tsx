import { Check, X } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { Avatar } from "@/components/ui/Avatar";
import { IconButton, IconTile, Progress, PushButton, Row } from "@/components/ui/primitives";
import { RouteChip } from "@/components/ui/RouteChip";
import { toErrorCode, type Problem } from "@/lib/errors";
import { fmt, plural, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { platformIcon } from "@/lib/present";
import { expiryText, metaLine, minutesUntil, sendSummary, summaryText } from "@/lib/summary";
import type { DevicePlatform, OutgoingOffer, TransferProgressEvent } from "@/lib/tauri";
import { formatBytes } from "@/lib/utils";
import { fraction, percentOf } from "@/state/requests-model";
import type { RequestCenter } from "@/state/requests";
import { useRate } from "./useRate";

/** Who a row is about: a person (monogram) or one of the user's devices (platform glyph). */
export type RowPeer = { kind: "person"; name: string } | { kind: "device"; name: string; platform: DevicePlatform };

export function PeerMark({ peer }: { peer: RowPeer }) {
  return peer.kind === "person" ? (
    <Avatar name={peer.name} size={24} />
  ) : (
    <IconTile icon={platformIcon(peer.platform)} />
  );
}

/**
 * One direct send in the sending strip (Transfer page) and in Activity (design-w2 4.4). It
 * says where the send stands in the receiver's terms, never more than is known: "Delivered"
 * only once this device saw them get everything, no percentage before bytes are counted, the
 * real time of the next attempt.
 */
export function OutgoingRow({
  t,
  locale,
  offer,
  peer,
  transfer,
  center,
  onSendAgain,
  activityRow,
  highlight,
  hideName,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  offer: OutgoingOffer;
  peer: RowPeer;
  /** The send's transfer row, once the receiver fetches. */
  transfer: TransferProgressEvent | undefined;
  center: RequestCenter;
  /** "Send Again" for one that expired (the files are where they were). */
  onSendAgain?: (offer: OutgoingOffer) => void;
  /** On Activity: the row is a stop of its keyboard list (↑/↓ move between rows). */
  activityRow?: boolean;
  /** A notification pointed at it (Activity): scrolled to and tinted for a moment. */
  highlight?: boolean;
  /** Under the person's or device's own detail: their name is the heading already. */
  hideName?: boolean;
}) {
  const rate = useRate(t, offer.state === "accepted" ? transfer : undefined);
  const name = offer.peer_name;
  /** The state line: with the name, or (under their own detail) without it. */
  const said = (named: string, nameless: string) => (hideName ? nameless : fmt(named, { name }));
  const summary = summaryText(t, locale, sendSummary(offer));
  const size = offer.total_bytes > 0 ? formatBytes(offer.total_bytes) : null;
  const busy = center.busy[offer.id];
  const problem: Problem | undefined = center.problems[offer.id];
  const cancelledHere = center.cancelled.has(offer.id);

  let state: React.ReactNode;
  let detail: React.ReactNode = null;
  let live = offer.state !== "delivered" && offer.state !== "refused" && offer.state !== "expired";
  if (cancelledHere) {
    state = t.outCancelled;
    live = false;
  } else if (offer.state === "queued") {
    state = said(t.outQueued, t.outQueuedThem);
    const next = offer.next_attempt_at ? minutesUntil(offer.next_attempt_at) : 0;
    detail = [
      next > 0 ? plural(locale, t.outNextTry, next) : t.outNextTrySoon,
      expiryText(t, locale, offer.expires_at),
    ]
      .filter(Boolean)
      .join(" · ");
  } else if (offer.state === "waiting") {
    state = said(t.outWaiting, t.outWaitingThem);
  } else if (offer.state === "accepted") {
    const value = fraction(transfer);
    if (value === undefined || !transfer) {
      state = t.outConnecting;
    } else {
      const line = rate.speed
        ? fmt(t.outProgress, { p: percentOf(value), speed: rate.speed })
        : fmt(t.tilePercent, { p: percentOf(value) });
      const spoken = rate.eta ? `${line} · ${rate.eta}` : line;
      state = spoken;
      detail = (
        <>
          <Progress value={value} label={fmt(t.annAccepted, { name })} valueText={spoken} />
          <span className="lt-progress-route">
            <RouteChip
              t={t}
              channel={transfer.channel}
              viaProxy={transfer.via_proxy}
              rttMs={transfer.rtt_ms}
            />
          </span>
        </>
      );
    }
  } else if (offer.state === "failed") {
    state = said(t.outFailed, t.outFailedThem);
  } else if (offer.state === "delivered") {
    state = (
      <span className="lt-ok-text inline-flex items-center gap-1">
        <Check strokeWidth={2.5} aria-hidden />
        {said(t.outDelivered, t.outDeliveredThem)}
      </span>
    );
  } else if (offer.state === "refused") {
    state = <span className="lt-danger-text">{said(t.outRefused, t.outRefusedThem)}</span>;
  } else {
    state =
      offer.error_code === "file_not_found" ? t.outExpiredGone : t.outExpired;
  }

  const canLink = !cancelledHere && (offer.state === "queued" || offer.state === "waiting" || offer.state === "refused");
  const canSendAgain =
    !cancelledHere && offer.state === "expired" && !!offer.local_path && offer.error_code !== "file_not_found";

  return (
    <Row
      role="listitem"
      className={activityRow ? "lt-row-focusable" : undefined}
      tabIndex={activityRow ? 0 : undefined}
      data-activity-row={activityRow ? "" : undefined}
      data-offer-id={offer.id}
      data-highlight={highlight || undefined}
      leading={<PeerMark peer={peer} />}
      label={metaLine([hideName ? null : name, summary, size])}
      title={offer.name}
      description={
        <>
          <span className="lt-send-state">{state}</span>
          {detail && <span className="lt-send-detail">{detail}</span>}
          {problem && <ErrorText t={t} problem={problem} className="lt-row-status" />}
          {offer.state === "failed" && offer.error_code && (
            <ErrorText
              t={t}
              problem={{ code: toErrorCode(offer.error_code), detail: "" }}
              live={false}
              className="lt-row-status"
            />
          )}
        </>
      }
    >
      {canLink && (
        <PushButton disabled={!!busy} onClick={() => void center.copyLinkInstead(offer)}>
          {t.outCopyLink}
        </PushButton>
      )}
      {canSendAgain && onSendAgain && (
        <PushButton onClick={() => onSendAgain(offer)}>{t.outSendAgain}</PushButton>
      )}
      {!cancelledHere &&
        (live ? (
          <IconButton
            aria-label={fmt(t.outCancelNamed, { summary, name })}
            title={t.cancel}
            disabled={!!busy}
            onClick={() => void center.cancelSend(offer)}
          >
            <X className="h-3.5 w-3.5" />
          </IconButton>
        ) : (
          <IconButton
            aria-label={fmt(t.outDismissNamed, { summary, name })}
            title={t.reqDismiss}
            onClick={() => center.dismissSend(offer.id)}
          >
            <X className="h-3.5 w-3.5" />
          </IconButton>
        ))}
    </Row>
  );
}
