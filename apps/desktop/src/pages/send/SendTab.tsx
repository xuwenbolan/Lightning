import { ArrowUpFromLine, Plus, X } from "lucide-react";
import { DeviceTile } from "@/components/DeviceTile";
import { Group, IconButton, PushButton, Row, Section, SectionHead } from "@/components/ui/primitives";
import { pickPaths } from "@/lib/files";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { baseName, parentDir } from "@/lib/paths";
import { canReceiveNow, fileIcon } from "@/lib/present";
import type { DevicePresence, TrustedDevice } from "@/lib/tauri";
import { shortcut } from "@/lib/utils";
import type { TransferSession } from "@/state/transfer";
import { CreatedBanner } from "./CreatedBanner";
import { LinkSection } from "./LinkSection";

/** Id of the control that adds files; it takes focus when the "link ready" banner goes away. */
export const PICK_FILES_ID = "pick-files";

/**
 * Sending, device first (AirDrop): the trusted devices as one-click targets, then what is
 * being sent, then the share link for everyone else.
 */
export function SendTab({
  t,
  locale,
  session,
  devices,
  presence,
  dropHover,
  openlistConfigured,
  onPick,
  onDismissCreated,
  onAddDevice,
  onOpenListSetup,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  session: TransferSession;
  devices: TrustedDevice[];
  presence: Record<string, DevicePresence>;
  /** Files are dragged over the window: `null` anywhere, or the drop target under them. */
  dropHover: string | null | undefined;
  openlistConfigured: boolean;
  onPick: (folder: boolean) => void;
  onDismissCreated: () => void;
  onAddDevice: () => void;
  onOpenListSetup: () => void;
}) {
  const { items } = session;
  const dragging = dropHover !== undefined;
  // Onto the list (or the empty drop zone) unless the pointer is over a device.
  const droppingHere = dragging && dropHover === null;

  // Devices that can take files right now come first (online desktops, and phones, whose files
  // wait in a queue); offline desktops after.
  const ready = (d: TrustedDevice) => canReceiveNow(d, presence[d.id]);
  const sortedDevices = [...devices].sort(
    (a, b) => Number(ready(b)) - Number(ready(a)) || a.name.localeCompare(b.name),
  );
  const onlineCount = devices.filter((d) => presence[d.id]?.online).length;

  /** AirDrop-style: one click sends to a trusted device. With nothing chosen yet, pick first. */
  async function sendTo(device: TrustedDevice) {
    let paths = items.map((item) => item.path);
    if (paths.length === 0) paths = (await pickPaths(false)).map((item) => item.path);
    await session.sendTo(device, paths);
  }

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
          {sortedDevices.map((device) => (
            <DeviceTile
              key={device.id}
              t={t}
              locale={locale}
              device={device}
              presence={presence[device.id]}
              send={session.deviceSends[device.id]}
              armed={items.length > 0}
              dropHover={dropHover === `device:${device.id}`}
              onSend={() => sendTo(device)}
            />
          ))}
          <button type="button" className="lt-tile lt-tile-add" onClick={onAddDevice}>
            <Plus aria-hidden />
            <span className="lt-tile-name">{t.addDevice}</span>
            <span className="lt-tile-status">{t.addDeviceHint}</span>
          </button>
        </div>
      </Section>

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
        openlistConfigured={openlistConfigured}
        onOpenListSetup={onOpenListSetup}
      />
    </>
  );
}
