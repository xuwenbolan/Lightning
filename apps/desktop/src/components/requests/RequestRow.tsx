import { useState } from "react";
import { Loader2 } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { PushButton, Row } from "@/components/ui/primitives";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { expiryText, summaryText, summaryTitle, tightQuotes } from "@/lib/summary";
import type { IncomingOffer, TrustedDevice } from "@/lib/tauri";
import { formatBytes, isMod } from "@/lib/utils";
import { useRequests } from "@/state/requests";
import { SenderMark } from "./RequestBar";

/**
 * A request in Activity's Requests group (design-w2 3.3; Activity places it): who and what,
 * how large and how long it lasts, Ignore and Accept. An ignored request offers Accept only.
 * A click on its text opens the details sheet. The actions come from the main window's
 * request center, so the bar, the sheet and this row stay in step. The row itself is one Tab
 * stop of Activity's keyboard list (design-w2 5.7): ↩ accepts, ⌘⌫ ignores.
 */
export function RequestRow({
  t,
  locale,
  offer,
  device,
  highlight,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  offer: IncomingOffer;
  /** The sending device, when the request is from one of the user's own. */
  device?: TrustedDevice;
  /** A notification pointed at it: Activity scrolls to it and tints it for a moment. */
  highlight?: boolean;
}) {
  const center = useRequests();
  const busy = center?.busy[offer.id];
  const problem = center?.problems[offer.id];
  const accept = () => {
    if (busy || !center) return;
    // A name conflict is accepted from the details, where the difference is spelled out.
    if (offer.name_conflict) center.openDetails(offer.id);
    else void center.accept(offer);
  };
  const summary = summaryText(t, locale, offer.summary);
  const line2 = [formatBytes(offer.summary.total_bytes), expiryText(t, locale, offer.expires_at)]
    .filter(Boolean)
    .join(" · ");
  return (
    <Row
      role="listitem"
      className="lt-request-row lt-row-focusable"
      tabIndex={0}
      data-activity-row=""
      data-offer-id={offer.id}
      data-highlight={highlight || undefined}
      onKeyDown={(e) => {
        if (e.target !== e.currentTarget || busy || !center) return;
        if (e.key === "Enter") {
          e.preventDefault();
          accept();
        } else if (offer.state === "pending" && isMod(e) && e.key === "Backspace") {
          e.preventDefault();
          void center.ignore(offer);
        }
      }}
      leading={<SenderMark offer={offer} device={device} size={24} />}
      label={
        <button
          type="button"
          tabIndex={-1}
          className="lt-request-line"
          title={summaryTitle(offer.summary)}
          onClick={() => center?.openDetails(offer.id)}
        >
          {tightQuotes(fmt(t.reqRowLine, { name: offer.shown_name, summary }))}
        </button>
      }
      description={
        <>
          {offer.name_conflict ? (
            <span className="lt-danger-text">{fmt(t.reqNameConflict, { name: offer.shown_name })}</span>
          ) : (
            line2
          )}
          {problem && <ErrorText t={t} problem={problem} className="lt-row-status" />}
        </>
      }
    >
      {offer.state === "pending" && (
        <PushButton
          aria-disabled={busy ? true : undefined}
          onClick={() => !busy && void center?.ignore(offer)}
        >
          {t.requestIgnore}
        </PushButton>
      )}
      <PushButton
        variant={offer.name_conflict ? "default" : "primary"}
        aria-disabled={busy ? true : undefined}
        onClick={accept}
      >
        {busy === "accept" && <Loader2 className="lt-spin" aria-hidden />}
        {t.requestAccept}
      </PushButton>
    </Row>
  );
}

/** The ignored requests at the end of the Requests group, folded: "Ignored (3)". */
export function IgnoredRequests({
  t,
  locale,
  offers,
  devices,
  lit = null,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  offers: readonly IncomingOffer[];
  devices: readonly TrustedDevice[];
  /** The request a notification pointed at: the fold opens when it is one of these. */
  lit?: string | null;
}) {
  const [open, setOpen] = useState(false);
  if (offers.length === 0) return null;
  const wanted = lit !== null && offers.some((o) => o.id === lit);
  return (
    <details
      className="lt-disclosure"
      open={open || wanted}
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary className="lt-row">
        <div className="lt-row-main">{fmt(t.reqIgnoredGroup, { n: offers.length })}</div>
      </summary>
      <div role="list" aria-label={fmt(t.reqIgnoredGroup, { n: offers.length })}>
        {offers.map((offer) => (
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
    </details>
  );
}
