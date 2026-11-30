import { useState } from "react";
import { ArrowUpFromLine, MoreHorizontal, Plus, UserPlus, X } from "lucide-react";
import { DeviceTile } from "@/components/DeviceTile";
import { PersonTile } from "@/components/PersonTile";
import { SendingStrip } from "@/components/requests/SendingStrip";
import { Group, IconButton, PushButton, Row, Section, SectionHead } from "@/components/ui/primitives";
import { pickPaths } from "@/lib/files";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { baseName, parentDir } from "@/lib/paths";
import { liveSendFor } from "@/lib/people";
import { canReceiveNow, fileIcon } from "@/lib/present";
import type {
  Contact,
  ContactPresence,
  DevicePresence,
  OutgoingOffer,
  TransferProgressEvent,
  TrustedDevice,
} from "@/lib/tauri";
import { shortcut } from "@/lib/utils";
import {
  PEOPLE_ROW,
  personTargets,
  recentTargets,
  rowWithMore,
  type SendTarget,
} from "@/state/requests-model";
import { useNow, type RequestCenter } from "@/state/requests";
import type { TransferSession } from "@/state/transfer";
import { CreatedBanner } from "./CreatedBanner";
import { LinkSection } from "./LinkSection";
import { SendToPicker } from "./SendToPicker";
import { tileMenu } from "./tiles";

/** Id of the control that adds files; it takes focus when the "link ready" banner goes away. */
export const PICK_FILES_ID = "pick-files";

/**
 * Sending, AirDrop-style: the user's devices and their People as one-click targets, the
 * sends under way, then what is being sent, then the share link for everyone else.
 */
export function SendTab({
  t,
  locale,
  session,
  devices,
  presence,
  contacts,
  contactPresence,
  outgoing,
  transfers,
  requests,
  onShowPeer,
  onInvitePerson,
  dropHover,
  cloudConfigured,
  onPick,
  onDismissCreated,
  onAddDevice,
  onCloudSetup,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  session: TransferSession;
  devices: TrustedDevice[];
  presence: Record<string, DevicePresence>;
  contacts: Contact[];
  contactPresence: Record<string, ContactPresence>;
  outgoing: OutgoingOffer[];
  transfers: readonly TransferProgressEvent[];
  requests: RequestCenter;
  onShowPeer: (target: SendTarget) => void;
  onInvitePerson: () => void;
  /** Files are dragged over the window: `null` anywhere, or the drop target under them. */
  dropHover: string | null | undefined;
  cloudConfigured: boolean;
  onPick: (folder: boolean) => void;
  onDismissCreated: () => void;
  onAddDevice: () => void;
  onCloudSetup: () => void;
}) {
  const { items } = session;
  const dragging = dropHover !== undefined;
  // Onto the list (or the empty drop zone) unless the pointer is over a device.
  const droppingHere = dragging && dropHover === null;

  const now = useNow(5000);
  const [picker, setPicker] = useState<HTMLElement | null>(null);

  // Devices that are reachable right now come first (online desktops, and phones, whose files
  // wait in a queue); offline desktops after. They take files too: the send waits for them.
  const ready = (d: TrustedDevice) => canReceiveNow(d, presence[d.id]);
  const sortedDevices = [...devices].sort(
    (a, b) => Number(ready(b)) - Number(ready(a)) || a.name.localeCompare(b.name),
  );
  const onlineCount = devices.filter((d) => presence[d.id]?.online).length;
  const people = personTargets(contacts, contactPresence);
  const row = rowWithMore(people, PEOPLE_ROW);

  /** AirDrop-style: one click sends. With nothing chosen yet, pick first. */
  async function sendTo(target: SendTarget, pick = items.length === 0) {
    let paths = items.map((item) => item.path);
    if (pick) paths = (await pickPaths(false)).map((item) => item.path);
    await session.sendTo(target, paths);
  }
  const menuFor = (target: SendTarget, send: OutgoingOffer | undefined) =>
    tileMenu(t, target, send, {
      sendFiles: () => void sendTo(target, true),
      cancel: (offer) => void requests.cancelSend(offer),
      copyLink: (offer) => void requests.copyLinkInstead(offer),
      show: () => onShowPeer(target),
    });

  return (
    <>
      {session.created && (
        <CreatedBanner
          t={t}
          locale={locale}
          created={session.created}
          onCopied={session.markCopied}
          onDismiss={onDismissCreated}
        />
      )}

      <Section>
        <SectionHead
          title={t.myDevices}
          trailing={devices.length > 0 ? fmt(t.devicesOnlineCount, { n: onlineCount }) : undefined}
        />
        <div className="lt-tiles">
          {sortedDevices.map((device) => {
            const target: SendTarget = { kind: "device", device };
            const send = liveSendFor(outgoing, "device", device.id, now);
            return (
              <DeviceTile
                key={device.id}
                t={t}
                locale={locale}
                device={device}
                presence={presence[device.id]}
                send={send}
                transfers={transfers}
                starting={session.deviceSends[device.id]}
                armed={items.length > 0}
                dropHover={dropHover === `device:${device.id}`}
                onSend={() => void sendTo(target)}
                menuItems={menuFor(target, send)}
              />
            );
          })}
          <button type="button" className="lt-tile lt-tile-add" onClick={onAddDevice}>
            <Plus aria-hidden />
            <span className="lt-tile-name">{t.addDevice}</span>
            <span className="lt-tile-status">{t.addDeviceHint}</span>
          </button>
        </div>
      </Section>

      <Section>
        {/* Inviting is the dashed tile at the end of the row; one way in, not two. */}
        <SectionHead title={t.peopleTitle} />
        <div className="lt-tiles">
          {row.shown.map((contact) => {
            const target: SendTarget = { kind: "person", contact };
            const send = liveSendFor(outgoing, "person", contact.id, now);
            return (
              <PersonTile
                key={contact.id}
                t={t}
                locale={locale}
                contact={contact}
                presence={contactPresence[contact.id]}
                send={send}
                transfers={transfers}
                starting={session.deviceSends[contact.id]}
                armed={items.length > 0}
                dropHover={dropHover === `person:${contact.id}`}
                onSend={() => void sendTo(target)}
                menuItems={menuFor(target, send)}
              />
            );
          })}
          {row.more > 0 && (
            <button
              type="button"
              className="lt-tile lt-tile-add"
              aria-haspopup="dialog"
              aria-expanded={picker !== null}
              onClick={(e) => setPicker(picker ? null : e.currentTarget)}
            >
              <MoreHorizontal aria-hidden />
              <span className="lt-tile-name">{fmt(t.moreTargets, { n: row.more })}</span>
            </button>
          )}
          <button type="button" className="lt-tile lt-tile-add" onClick={onInvitePerson}>
            <UserPlus aria-hidden />
            <span className="lt-tile-name">{t.invitePersonTile}</span>
            {/* Always: the tile is as tall as its neighbours. */}
            <span className="lt-tile-status">{t.invitePersonHint}</span>
          </button>
        </div>
        {picker && (
          <SendToPicker
            t={t}
            anchor={picker}
            targets={recentTargets(devices, contacts, outgoing, presence, contactPresence)}
            onClose={() => setPicker(null)}
            onPick={(target) => {
              setPicker(null);
              void sendTo(target);
            }}
          />
        )}
      </Section>

      <SendingStrip
        t={t}
        locale={locale}
        outgoing={outgoing}
        transfers={transfers}
        devices={devices}
        contacts={contacts}
        sends={session.deviceSends}
        center={requests}
        onDismissFailure={session.dismissSendFailure}
        onSendAgain={(offer) => {
          const target: SendTarget | undefined =
            offer.peer_kind === "device"
              ? devices
                  .filter((d) => d.id === offer.peer_id)
                  .map((device) => ({ kind: "device" as const, device }))[0]
              : contacts
                  .filter((c) => c.id === offer.peer_id)
                  .map((contact) => ({ kind: "person" as const, contact }))[0];
          if (target && offer.local_path) void session.sendTo(target, [offer.local_path]);
        }}
      />

      <Section>
        {items.length === 0 ? (
          <div className="lt-drop" data-active={droppingHere || undefined}>
            <ArrowUpFromLine className="lt-drop-icon" strokeWidth={1.5} aria-hidden />
            <div className="lt-drop-title">{t.dropTitle}</div>
            <div className="lt-secondary lt-small">{t.dropSubtitle}</div>
            <div className="lt-drop-actions">
              <PushButton id={PICK_FILES_ID} title={shortcut("O")} onClick={() => onPick(false)}>
                {t.pickFiles}
              </PushButton>
              <PushButton title={shortcut("O", { shift: true })} onClick={() => onPick(true)}>
                {t.pickFolder}
              </PushButton>
            </div>
          </div>
        ) : (
          <Group active={droppingHere}>
            <div className="lt-filelist" role="list" aria-label={t.selectedFiles}>
              {items.map((item) => {
                const Icon = fileIcon(item.path, item.folder);
                return (
                  <Row
                    role="listitem"
                    key={item.path}
                    title={item.path}
                    leading={<Icon className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.5} />}
                    label={
                      <span className="lt-file-name">
                        <span>{baseName(item.path)}</span>
                        <span className="lt-small lt-secondary lt-truncate">
                          {parentDir(item.path)}
                        </span>
                      </span>
                    }
                  >
                    <IconButton
                      aria-label={fmt(t.removeItemNamed, { name: baseName(item.path) })}
                      title={t.removeItem}
                      onClick={() => session.removeItem(item.path)}
                    >
                      <X className="h-3.5 w-3.5" />
                    </IconButton>
                  </Row>
                );
              })}
            </div>
            <div className="lt-row lt-row-links">
              <button
                type="button"
                id={PICK_FILES_ID}
                className="lt-link"
                title={shortcut("O")}
                onClick={() => onPick(false)}
              >
                <Plus strokeWidth={2} aria-hidden />
                {t.addFilesShort}
                <span className="lt-kbd" aria-hidden>
                  {shortcut("O")}
                </span>
              </button>
              <button
                type="button"
                className="lt-link"
                title={shortcut("O", { shift: true })}
                onClick={() => onPick(true)}
              >
                <Plus strokeWidth={2} aria-hidden />
                {t.addFolderShort}
                <span className="lt-kbd" aria-hidden>
                  {shortcut("O", { shift: true })}
                </span>
              </button>
            </div>
          </Group>
        )}
      </Section>

      <LinkSection
        t={t}
        locale={locale}
        options={session.options}
        setOptions={session.setOptions}
        open={session.optionsOpen}
        setOpen={session.setOptionsOpen}
        cloudConfigured={cloudConfigured}
        onCloudSetup={onCloudSetup}
      />
    </>
  );
}
