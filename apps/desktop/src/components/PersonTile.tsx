import { useRef } from "react";
import { Avatar } from "@/components/ui/Avatar";
import { StatusDot } from "@/components/ui/primitives";
import { useContextMenu, type MenuItem } from "@/components/ui/Menu";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { personStatus, preparingFor, sendStatus } from "@/lib/people";
import { relativeTime } from "@/lib/present";
import type { Contact, ContactPresence, OutgoingOffer, TransferProgressEvent } from "@/lib/tauri";
import type { DeviceSend } from "@/state/transfer";
import { clickOpensMenu, startingLine, statusLabel, TileProgress, TileSendLine } from "./DeviceTile";

/** `data-drop-target` of a person: files dropped on an element carrying it are sent to them. */
export const personDropTarget = (contactId: string) => `person:${contactId}`;

/**
 * A person as a send target (Transfer page, Quick Send): their monogram, name and status. An
 * offline person is not disabled: the send waits until they are online. A click sends (picks
 * files first when none are chosen); while a send to them is live it opens the menu instead.
 * Blocked people never get a tile.
 */
export function PersonTile({
  t,
  locale,
  contact,
  presence,
  send,
  transfers = [],
  starting,
  progress,
  armed,
  dropHover,
  onSend,
  menuItems = [],
}: {
  t: Dictionary;
  locale: SupportedLocale;
  contact: Contact;
  presence: ContactPresence | undefined;
  /** The send to them under way or just ended (`liveSendFor`). */
  send: OutgoingOffer | undefined;
  /** Transfer rows, for the percentage of an accepted send. */
  transfers?: readonly TransferProgressEvent[];
  /** This window's own request to send, before the core answered. */
  starting?: DeviceSend;
  /** Percent done, when the caller knows it better than `transfers` (0…100). */
  progress?: number;
  armed: boolean;
  dropHover?: boolean;
  onSend: () => void;
  menuItems?: MenuItem[];
}) {
  const ref = useRef<HTMLButtonElement>(null);
  const { menu, open: openMenu } = useContextMenu(
    ref,
    menuItems,
    fmt(t.tileMenuLabel, { name: contact.name }),
  );
  let status = sendStatus(send, transfers, preparingFor(transfers, contact.id));
  if (
    status &&
    progress !== undefined &&
    (status.kind === "connecting" || status.kind === "transferring")
  ) {
    status = { kind: "transferring", percent: Math.round(progress) };
  }
  const line = personStatus(t, (iso) => relativeTime(locale, iso), contact, presence, null);
  const statusText = status ? statusLabel(t, status) : line.text;
  return (
    <>
      <button
        ref={ref}
        type="button"
        className="lt-tile lt-person-tile"
        aria-label={fmt(t.peopleTileLabel, { name: contact.name, status: statusText })}
        aria-busy={starting?.kind === "sending" || status?.kind === "preparing" || undefined}
        data-armed={armed || undefined}
        data-drop={dropHover || undefined}
        data-drop-target={personDropTarget(contact.id)}
        title={fmt(t.peopleSendTo, { name: contact.name })}
        onClick={() => {
          if (clickOpensMenu(send) && menuItems.length > 0) openMenu();
          else onSend();
        }}
      >
        <Avatar name={contact.name} size={32} suggested={contact.state === "suggested"} />
        <span className="lt-tile-name lt-truncate">{contact.name}</span>
        <span className="lt-tile-status">
          {startingLine(t, starting, status) ??
            (status ? (
              <TileSendLine t={t} status={status} />
          ) : (
            <>
              {line.tone !== "none" && <StatusDot tone={line.tone} />}
              <span className="lt-truncate">{line.text}</span>
            </>
          ))}
        </span>
        {status?.kind === "transferring" && <TileProgress percent={status.percent} />}
      </button>
      {menu}
    </>
  );
}
