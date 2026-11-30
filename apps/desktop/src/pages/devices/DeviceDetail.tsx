import { useState } from "react";
import { ErrorText } from "@/components/ErrorText";
import { NoticeBar } from "@/components/NoticeBar";
import { Fingerprint } from "@/components/ui/Fingerprint";
import {
  ConfirmButton,
  Group,
  IconTile,
  PushButton,
  Row,
  Section,
  StatusDot,
  Toggle,
} from "@/components/ui/primitives";
import { toProblem, type Problem } from "@/lib/errors";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { clipboardLanReason, type StatusLine } from "@/lib/people";
import {
  canPushTo,
  channelLabel,
  isPhone,
  platformIcon,
  platformLabel,
  relativeTime,
} from "@/lib/present";
import {
  api,
  type DevicePresence,
  type OutboxItem,
  type OutgoingOffer,
  type TransferProgressEvent,
  type TrustedDevice,
} from "@/lib/tauri";
import { formatBytes } from "@/lib/utils";
import type { CoreData } from "@/state/core-data";
import { PeerSends } from "../people/PeerSends";
import { SendZone } from "../people/SendZone";
import { PhoneOutbox } from "./PhoneOutbox";

export function DeviceDetail({
  t,
  locale,
  device,
  label,
  status,
  presence,
  outbox,
  sends,
  transfers,
  limitBytes,
  dropHover,
  data,
  onRemoved,
  onRelink,
  onPick,
  onAddDevice,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  device: TrustedDevice;
  /** The name as the list shows it (with the platform when two devices share a name). */
  label: string;
  status: StatusLine;
  presence: DevicePresence | undefined;
  outbox: OutboxItem[];
  /** Sends to this desktop under way or just ended. */
  sends: OutgoingOffer[];
  transfers: TransferProgressEvent[];
  /** `receive.auto_accept_max_bytes`. */
  limitBytes: number;
  dropHover: boolean;
  data: Pick<CoreData, "deviceChanged" | "deviceRemoved" | "refreshDevices">;
  onRemoved: () => void;
  /** Show a new pairing QR for this phone (its page no longer reaches this computer). */
  onRelink: (device: TrustedDevice) => Promise<void>;
  /** Pick files (or a folder) and send them to this desktop. */
  onPick: (folder: boolean) => void;
  /** Open the device invite sheet (to pair again after the other side removed this one). */
  onAddDevice: () => void;
}) {
  const Icon = platformIcon(device.platform);
  const desktop = canPushTo(device);
  const removedThere = !!presence?.not_trusted_back;
  const channel = (kind: DevicePresence["channel"]) => channelLabel(t, kind);
  const lanReason = desktop ? clipboardLanReason(t, device.name, presence, channel) : null;
  // A switch shows the new position while it is being saved, and what is really stored once
  // the answer is in: a failed save puts it back instead of leaving a state nobody saved.
  const [saving, setSaving] = useState<{ accept: boolean; sync: boolean } | null>(null);
  const [optionsProblem, setOptionsProblem] = useState<Problem | null>(null);
  const [removeProblem, setRemoveProblem] = useState<Problem | null>(null);
  const [relinkProblem, setRelinkProblem] = useState<Problem | null>(null);
  const [relinking, setRelinking] = useState(false);
  const accept = saving?.accept ?? device.auto_accept_files;
  const sync = saving?.sync ?? device.sync_clipboard;

  async function save(nextAccept: boolean, nextSync: boolean) {
    if (saving) return;
    setOptionsProblem(null);
    setSaving({ accept: nextAccept, sync: nextSync });
    try {
      data.deviceChanged(await api.updateDeviceOptions(device.id, nextAccept, nextSync));
    } catch (error) {
      const problem = toProblem(error);
      setOptionsProblem(problem);
      // The device is gone (removed in the meantime): show the list as it is now.
      if (problem.code === "device_not_found") void data.refreshDevices();
    } finally {
      setSaving(null);
    }
  }

  // Online: how it is reached and how fast, unless a send to it says more.
  const statusLine =
    presence?.online && !removedThere && status.tone === "ok"
      ? [
          t.deviceOnline,
          channelLabel(t, presence.channel),
          presence.rtt_ms != null ? `${presence.rtt_ms} ms` : null,
        ]
          .filter(Boolean)
          .join(" · ")
      : status.text;

  return (
    <>
      <div className="lt-detail-head">
        <IconTile icon={Icon} size="lg" />
        <div className="min-w-0">
          <h3 className="lt-detail-title lt-truncate" title={device.name}>
            {label}
          </h3>
          <div className="lt-list-item-sub">
            {status.tone !== "none" && <StatusDot tone={status.tone} />}
            <span className="lt-truncate" data-emphasis={status.emphasis}>
              {statusLine}
            </span>
          </div>
        </div>
      </div>

      {removedThere && (
        <div className="lt-people-notice">
          <NoticeBar action={t.addDeviceEllipsis} onAction={onAddDevice}>
            {fmt(t.peopleRemovedThereNotice, { name: device.name })}
          </NoticeBar>
        </div>
      )}

      {isPhone(device) && (
        <PhoneOutbox t={t} device={device} items={outbox} dropHover={dropHover} />
      )}
      {desktop && !removedThere && (
        <>
          <SendZone
            t={t}
            name={device.name}
            target={`device:${device.id}`}
            dropHover={dropHover}
            onPick={onPick}
          />
          <PeerSends
            t={t}
            locale={locale}
            peer={{ kind: "device", name: device.name, platform: device.platform }}
            sends={sends}
            transfers={transfers}
          />
        </>
      )}

      <Section
        title={t.trustTitle}
        note={optionsProblem ? <ErrorText t={t} problem={optionsProblem} /> : t.devicesSubtitle}
      >
        <Group>
          {desktop && (
            <Row
              label={t.trustAutoAccept}
              description={fmt(t.trustAutoAcceptLimit, { size: formatBytes(limitBytes) })}
            >
              <Toggle
                label={t.trustAutoAccept}
                checked={accept}
                disabled={saving !== null}
                onChange={(v) => save(v, sync)}
              />
            </Row>
          )}
          <Row
            label={t.trustClipboard}
            // A desktop only pushes to a desktop that trusts it back, and only on the same
            // local network; say which applies right now.
            description={
              <>
                {desktop ? t.trustClipboardDescDesktop : t.trustClipboardDesc}
                <span className="lt-people-lan">
                  {t.clipLanOnly}
                  {lanReason && sync && `${t.sentenceGap}${lanReason}`}
                </span>
              </>
            }
          >
            <Toggle
              label={t.trustClipboard}
              checked={sync}
              disabled={saving !== null}
              onChange={(v) => save(accept, v)}
            />
          </Row>
        </Group>
      </Section>

      <Section title={t.deviceInfoTitle}>
        <Group>
          {/* What it is, not how it connects: the header says that (online · relay). */}
          <Row label={t.deviceKind}>
            <span className="lt-secondary">
              {platformLabel(t, device.platform)} · {desktop ? t.deviceConnP2p : t.deviceConnShortcuts}
            </span>
          </Row>
          {device.iroh_node_id && (
            <Row label={t.peopleDeviceId}>
              <Fingerprint nodeId={device.iroh_node_id} copy />
            </Row>
          )}
          <Row label={t.deviceLastSeenLabel}>
            <span className="lt-secondary">
              {presence?.online
                ? t.deviceNow
                : device.last_seen_at
                  ? relativeTime(locale, device.last_seen_at)
                  : t.deviceNever}
            </span>
          </Row>
          <Row label={t.deviceAddedLabel}>
            <span className="lt-secondary">
              {new Date(device.created_at).toLocaleDateString(locale, {
                year: "numeric",
                month: "short",
                day: "numeric",
              })}
            </span>
          </Row>
        </Group>
      </Section>

      <Section>
        <Group>
          {isPhone(device) && (
            <Row
              label={t.relinkPhone}
              description={
                <>
                  {t.relinkPhoneDesc}
                  {relinkProblem && (
                    <ErrorText t={t} problem={relinkProblem} className="lt-row-status" />
                  )}
                </>
              }
            >
              <PushButton
                disabled={relinking}
                onClick={async () => {
                  setRelinkProblem(null);
                  setRelinking(true);
                  try {
                    await onRelink(device);
                  } catch (error) {
                    setRelinkProblem(toProblem(error));
                  } finally {
                    setRelinking(false);
                  }
                }}
              >
                {t.relinkPhoneBtn}
              </PushButton>
            </Row>
          )}
          <Row
            label={t.removeDevice}
            description={
              <>
                {t.removeDeviceDesc}
                {removeProblem && (
                  <ErrorText t={t} problem={removeProblem} className="lt-row-status" />
                )}
              </>
            }
          >
            <ConfirmButton
              danger
              label={t.removeDeviceBtn}
              cancelLabel={t.cancel}
              confirmLabel={t.confirmRemove}
              onConfirm={async () => {
                setRemoveProblem(null);
                try {
                  await api.removeDevice(device.id);
                  data.deviceRemoved(device.id);
                  onRemoved();
                } catch (error) {
                  setRemoveProblem(toProblem(error));
                }
              }}
            />
          </Row>
        </Group>
      </Section>
    </>
  );
}
