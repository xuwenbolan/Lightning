import { X } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { Group, IconButton, Row, Section, SectionHead } from "@/components/ui/primitives";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { baseName } from "@/lib/paths";
import { api, type Contact, type OutgoingOffer, type TransferProgressEvent, type TrustedDevice } from "@/lib/tauri";
import { truncateMiddle } from "@/lib/summary";
import { percentOf, preparingSends, stripSends, transferForOffer } from "@/state/requests-model";
import { useNow, type RequestCenter } from "@/state/requests";
import type { DeviceSend } from "@/state/transfer";
import { OutgoingRow, PeerMark, type RowPeer } from "./OutgoingRow";

/**
 * The sends of the last few minutes on the Transfer page (design-w2 4.4): ones being prepared,
 * ones that could not be started, and every direct send until it has ended for ten minutes.
 * Nothing at all while there is none.
 */
export function SendingStrip({
  t,
  locale,
  outgoing,
  transfers,
  devices,
  contacts,
  sends,
  center,
  onDismissFailure,
  onSendAgain,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  outgoing: readonly OutgoingOffer[];
  transfers: readonly TransferProgressEvent[];
  devices: readonly TrustedDevice[];
  contacts: readonly Contact[];
  /** This window's own calls to send, by target id (failures to start are rows here). */
  sends: Readonly<Record<string, DeviceSend>>;
  center: RequestCenter;
  onDismissFailure: (targetId: string) => void;
  onSendAgain: (offer: OutgoingOffer) => void;
}) {
  const now = useNow(15_000);
  const peerOf = (kind: "device" | "person", id: string, name: string): RowPeer => {
    if (kind === "device") {
      const device = devices.find((d) => d.id === id);
      return { kind: "device", name, platform: device?.platform ?? "unknown" };
    }
    return { kind: "person", name };
  };
  const shown = stripSends(outgoing, center.dismissed, now).concat(
    // Cancelled here: "Cancelled" for a moment before the row leaves.
    outgoing.filter((offer) => offer.state === "cancelled" && center.cancelled.has(offer.id)),
  );
  const preparing = preparingSends(transfers);
  const failures = Object.entries(sends).flatMap(([id, send]) =>
    send.kind === "error" ? [{ id, send }] : [],
  );
  if (shown.length === 0 && preparing.length === 0 && failures.length === 0) return null;

  return (
    <Section>
      <SectionHead title={t.sendingTitle} />
      <Group>
        <div role="list" aria-label={t.sendingTitle}>
          {failures.map(({ id, send }) => {
            const target =
              contacts.find((c) => c.id === id) !== undefined
                ? peerOf("person", id, send.name)
                : peerOf("device", id, send.name);
            const what = send.paths.length === 1 ? truncateMiddle(baseName(send.paths[0])) : null;
            return (
              <Row
                key={`failed-${id}`}
                role="listitem"
                leading={<PeerMark peer={target} />}
                label={[send.name, what].filter(Boolean).join(" · ")}
                description={
                  <>
                    <span className="lt-send-state">{fmt(t.outStartFailed, { name: send.name })}</span>
                    <ErrorText t={t} problem={send.problem} className="lt-row-status" />
                  </>
                }
              >
                <IconButton
                  aria-label={fmt(t.dismissNamed, { name: send.name })}
                  title={t.reqDismiss}
                  onClick={() => onDismissFailure(id)}
                >
                  <X className="h-3.5 w-3.5" />
                </IconButton>
              </Row>
            );
          })}
          {preparing.map((tr) => {
            const peer = tr.peer!;
            const value = tr.total_bytes > 0 ? tr.bytes_done / tr.total_bytes : 0;
            const what = truncateMiddle(tr.name);
            return (
              <Row
                key={tr.task_id}
                role="listitem"
                leading={<PeerMark peer={peerOf(peer.kind, peer.id, peer.name)} />}
                label={`${peer.name} · ${what}`}
                description={
                  <span className="lt-send-state lt-tabular">
                    {fmt(t.outPreparing, { p: percentOf(value) })}
                  </span>
                }
              >
                <IconButton
                  aria-label={fmt(t.outCancelPreparing, { summary: what })}
                  title={t.cancel}
                  onClick={() => void api.cancelTransfer(tr.task_id).catch(() => {})}
                >
                  <X className="h-3.5 w-3.5" />
                </IconButton>
              </Row>
            );
          })}
          {shown.map((offer) => (
            <OutgoingRow
              key={offer.id}
              t={t}
              locale={locale}
              offer={offer}
              peer={peerOf(offer.peer_kind, offer.peer_id, offer.peer_name)}
              transfer={transferForOffer(transfers, offer, "send")}
              center={center}
              onSendAgain={onSendAgain}
            />
          ))}
        </div>
      </Group>
    </Section>
  );
}
