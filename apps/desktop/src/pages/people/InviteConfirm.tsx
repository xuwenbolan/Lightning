import { Avatar } from "@/components/ui/Avatar";
import { Fingerprint } from "@/components/ui/Fingerprint";
import { IconTile } from "@/components/ui/primitives";
import { fmt, type Dictionary } from "@/lib/i18n";
import { platformIcon, platformLabel } from "@/lib/present";
import type { InviteDetails } from "@/lib/tauri";

/** The inviter's name as their invite gives it, or null when it gives none. */
export const inviteName = (details: InviteDetails) => details.name?.trim() || null;

/**
 * Step 2 of using someone's invite: who made it (name, platform, Device ID) and what adding
 * them does. A device invite says plainly that trust is given away.
 */
export function InviteConfirm({
  t,
  details,
  alreadyThere,
}: {
  t: Dictionary;
  details: InviteDetails;
  /** They are already one of the People (or devices): say so instead of the consequences. */
  alreadyThere: boolean;
}) {
  const device = details.kind === "device";
  const name = inviteName(details);
  const shown = name ?? t.enterInviteThisPerson;
  const known = details.known_as;
  return (
    <div className="lt-invite-confirm">
      <div className="lt-detail-head">
        {device ? (
          <IconTile icon={platformIcon(details.platform)} size="lg" />
        ) : (
          <Avatar name={shown} size={48} />
        )}
        <div className="lt-people-head-main">
          <div className="lt-detail-title lt-truncate" title={shown}>
            {shown}
          </div>
          <div className="lt-list-item-sub lt-invite-facts">
            {details.platform !== "unknown" && <span>{platformLabel(t, details.platform)} ·</span>}
            <span>{t.peopleDeviceId}</span>
            <Fingerprint nodeId={details.node_id} />
          </div>
        </div>
      </div>
      {alreadyThere && known ? (
        <p>
          {fmt(known.kind === "device" ? t.enterInviteKnownDevice : t.enterInviteKnownPerson, {
            name: known.name,
          })}
        </p>
      ) : (
        <>
          <p>{device ? t.enterInviteDeviceBody : fmt(t.enterInvitePersonBody, { name: shown })}</p>
          {device && known?.kind === "person" && (
            <p className="lt-note">{fmt(t.enterInviteReplacesContact, { name: known.name })}</p>
          )}
          {device && known?.kind === "device" && (
            <p className="lt-note">{fmt(t.enterInviteKnownDevice, { name: known.name })}</p>
          )}
        </>
      )}
    </div>
  );
}
