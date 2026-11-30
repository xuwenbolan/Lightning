import { Group } from "@/components/ui/primitives";
import { OutgoingRow, type RowPeer } from "@/components/requests/OutgoingRow";
import type { Dictionary, SupportedLocale } from "@/lib/i18n";
import type { OutgoingOffer, TransferProgressEvent } from "@/lib/tauri";
import { transferForOffer } from "@/state/requests-model";
import { useRequests } from "@/state/requests";

/**
 * Sends to one person or device that are under way or ended a little while ago, under their
 * detail: the same rows as the Transfer page's sending strip (cancel, copy the link instead,
 * send again), so both say the same thing.
 */
export function PeerSends({
  t,
  locale,
  peer,
  sends,
  transfers,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  peer: RowPeer;
  sends: OutgoingOffer[];
  transfers: readonly TransferProgressEvent[];
}) {
  const center = useRequests();
  const shown = center ? sends.filter((offer) => !center.dismissed.has(offer.id)) : [];
  if (!center || shown.length === 0) return null;
  return (
    <div className="lt-people-sends">
      <Group>
        <div role="list" aria-label={t.sendingTitle}>
          {shown.map((offer) => (
            <OutgoingRow
              key={offer.id}
              t={t}
              locale={locale}
              offer={offer}
              peer={peer}
              transfer={transferForOffer(transfers, offer, "send")}
              center={center}
              hideName
            />
          ))}
        </div>
      </Group>
    </div>
  );
}
