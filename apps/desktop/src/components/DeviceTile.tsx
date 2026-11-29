import { Check, Loader2 } from "lucide-react";
import { StatusDot } from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { canReceiveNow, deviceStatus, isPhone, platformIcon } from "@/lib/present";
import type { DevicePresence, TrustedDevice } from "@/lib/tauri";
import type { DeviceSend } from "@/state/transfer";

/** `data-drop-target` of a device: files dropped on an element carrying it go to that device. */
export const deviceDropTarget = (deviceId: string) => `device:${deviceId}`;

/**
 * A trusted device as a one-click (or one-drop) send target, on the Transfer page and in Quick
 * Send. A device that cannot take files right now stays focusable and says why, instead of
 * being a dead `disabled` button whose reason only a mouse can find.
 */
export function DeviceTile({
  t,
  locale,
  device,
  presence,
  send,
  armed,
  dropHover,
  busy,
  onSend,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  device: TrustedDevice;
  presence: DevicePresence | undefined;
  send: DeviceSend | undefined;
  /** Files are chosen: a click sends them. */
  armed: boolean;
  /** Dragged files are over this tile. */
  dropHover?: boolean;
  /** Something else is running that this tile has to wait for. */
  busy?: boolean;
  onSend: () => void;
}) {
  const Icon = platformIcon(device.platform);
  const phone = isPhone(device);
  const ready = canReceiveNow(device, presence);
  const st = deviceStatus(t, locale, device, presence);
  const usable = ready && !busy;

  let statusLine: React.ReactNode = (
    <>
      <StatusDot tone={st.tone} />
      <span className="lt-truncate">{st.text}</span>
    </>
  );
  if (send?.kind === "sending") {
    statusLine = (
      <>
        <Loader2 className="lt-spin" aria-hidden />
        {t.deviceSending}
      </>
    );
  } else if (send?.kind === "sent") {
    statusLine = (
      <span className="lt-ok-text inline-flex items-center gap-1">
        <Check strokeWidth={2.5} aria-hidden />
        {phone ? t.deviceQueued : t.deviceSent}
      </span>
    );
  } else if (send?.kind === "error") {
    statusLine = <span className="lt-danger-text lt-truncate">{t.deviceSendFailed}</span>;
  }

  const hint = phone
    ? fmt(t.devicePhoneQueueHint, { name: device.name })
    : ready
      ? fmt(t.deviceSendHint, { name: device.name })
      : fmt(t.deviceOfflineHint, { name: device.name });

  return (
    <button
      type="button"
      className="lt-tile"
      aria-disabled={!usable || undefined}
      aria-busy={send?.kind === "sending" || undefined}
      data-armed={armed && usable}
      data-drop={dropHover || undefined}
      data-drop-target={usable ? deviceDropTarget(device.id) : undefined}
      title={hint}
      onClick={() => {
        if (usable) onSend();
        // The tile looks unavailable; a click on it still deserves the reason.
        else if (!ready) announce(hint);
      }}
    >
      <Icon aria-hidden />
      <span className="lt-tile-name lt-truncate">{device.name}</span>
      <span className="lt-tile-status">{statusLine}</span>
    </button>
  );
}
