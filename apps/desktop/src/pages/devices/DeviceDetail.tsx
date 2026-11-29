import { useState } from "react";
import { ErrorText } from "@/components/ErrorText";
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
import type { Dictionary, SupportedLocale } from "@/lib/i18n";
import {
  canPushTo,
  channelLabel,
  deviceStatus,
  isPhone,
  platformIcon,
  platformLabel,
  relativeTime,
} from "@/lib/present";
import { api, type DevicePresence, type OutboxItem, type TrustedDevice } from "@/lib/tauri";
import type { CoreData } from "@/state/core-data";
import { PhoneOutbox } from "./PhoneOutbox";

export function DeviceDetail({
  t,
  locale,
  device,
  presence,
  outbox,
  dropHover,
  data,
  onRemoved,
  onRelink,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  device: TrustedDevice;
  presence: DevicePresence | undefined;
  outbox: OutboxItem[];
  dropHover: boolean;
  data: Pick<CoreData, "deviceChanged" | "deviceRemoved" | "refreshDevices">;
  onRemoved: () => void;
  /** Show a new pairing QR for this phone (its page no longer reaches this computer). */
  onRelink: (device: TrustedDevice) => Promise<void>;
}) {
  const Icon = platformIcon(device.platform);
  const st = deviceStatus(t, locale, device, presence);
  const desktop = canPushTo(device);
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

  const statusLine = presence?.online
    ? [
        t.deviceOnline,
        channelLabel(t, presence.channel),
        presence.rtt_ms != null ? `${presence.rtt_ms} ms` : null,
      ]
        .filter(Boolean)
        .join(" · ")
    : st.text;

  return (
    <>
      <div className="lt-detail-head">
        <IconTile icon={Icon} size="lg" />
        <div className="min-w-0">
          <h3 className="lt-detail-title lt-truncate">{device.name}</h3>
          <div className="lt-list-item-sub">
            <StatusDot tone={st.tone} />
            {statusLine}
          </div>
        </div>
      </div>

      {isPhone(device) && (
        <PhoneOutbox t={t} device={device} items={outbox} dropHover={dropHover} />
      )}

      <Section
        title={t.trustTitle}
        note={optionsProblem ? <ErrorText t={t} problem={optionsProblem} /> : t.devicesSubtitle}
      >
        <Group>
          {desktop && (
            <Row label={t.trustAutoAccept} description={t.trustAutoAcceptDesc}>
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
            // A desktop only pushes to a desktop that trusts it back.
            description={desktop ? t.trustClipboardDescDesktop : t.trustClipboardDesc}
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
          <Row label={t.deviceKind}>
            <span className="lt-secondary">{platformLabel(t, device.platform)}</span>
          </Row>
          <Row label={t.deviceConnection}>
            <span className="lt-secondary">
              {desktop ? t.deviceConnP2p : t.deviceConnShortcuts}
            </span>
          </Row>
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
