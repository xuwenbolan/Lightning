import { useLayoutEffect, useRef } from "react";
import { Check, Loader2 } from "lucide-react";
import { StatusDot } from "@/components/ui/primitives";
import { useContextMenu, type MenuItem } from "@/components/ui/Menu";
import { announce } from "@/lib/announce";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { deviceLine, isLiveOffer, preparingFor, sendStatus, type SendStatus } from "@/lib/people";
import { channelLabel, isPhone, platformIcon, relativeTime } from "@/lib/present";
import type {
  DevicePresence,
  OutgoingOffer,
  TransferProgressEvent,
  TrustedDevice,
} from "@/lib/tauri";
import type { DeviceSend } from "@/state/transfer";

/** `data-drop-target` of a device: files dropped on an element carrying it go to that device. */
export const deviceDropTarget = (deviceId: string) => `device:${deviceId}`;

/** The 2 px progress line along a tile's bottom edge (0…100), drawn without inline styles. */
export function TileProgress({ percent }: { percent: number }) {
  const ref = useRef<HTMLSpanElement>(null);
  // Set through the CSSOM: the fraction is only known at run time.
  useLayoutEffect(() => {
    ref.current?.style.setProperty("--tile-progress", `${percent / 100}`);
  }, [percent]);
  return <span ref={ref} className="lt-tile-progress" aria-hidden />;
}

/** What a tile's line says while a send is live, or after it ended (4.2). */
export function TileSendLine({ t, status }: { t: Dictionary; status: SendStatus }) {
  switch (status.kind) {
    case "preparing":
      return (
        <>
          <Loader2 className="lt-spin" aria-hidden />
          <span className="lt-truncate">
            {status.percent === null
              ? t.peoplePreparing
              : fmt(t.peoplePreparingPercent, { n: status.percent })}
          </span>
        </>
      );
    case "delivered":
      return <span className="lt-ok-text lt-truncate">{t.peopleDelivered}</span>;
    case "refused":
      return <span className="lt-danger-text lt-truncate">{t.peopleNotAccepted}</span>;
    case "queued":
      return <span className="lt-truncate">{t.peopleWhenOnline}</span>;
    case "waiting":
      return <span className="lt-truncate">{t.peopleWaiting}</span>;
    case "connecting":
      return <span className="lt-truncate">{t.peopleConnecting}</span>;
    case "transferring":
      return <span className="lt-tabular">{status.percent}%</span>;
    case "failed":
      return <span className="lt-truncate">{t.peopleTheirDownloadFailed}</span>;
  }
}

/**
 * The line of a tile while this window's own request to send is on its way to the core, or
 * just after it answered; null when that says nothing the send itself does not.
 */
export function startingLine(
  t: Dictionary,
  starting: DeviceSend | undefined,
  status: SendStatus | null,
  phone = false,
): React.ReactNode {
  if (starting?.kind === "sending") {
    return (
      <>
        <Loader2 className="lt-spin" aria-hidden />
        {t.deviceSending}
      </>
    );
  }
  if (status) return null;
  if (starting?.kind === "sent") {
    return (
      <span className="lt-ok-text inline-flex items-center gap-1">
        <Check strokeWidth={2.5} aria-hidden />
        {phone ? t.deviceQueued : t.deviceSent}
      </span>
    );
  }
  if (starting?.kind === "error") {
    return <span className="lt-danger-text lt-truncate">{t.deviceSendFailed}</span>;
  }
  return null;
}

/** Whether a click on a tile opens its menu (a send is live) instead of sending again. */
export const clickOpensMenu = (send: OutgoingOffer | undefined) =>
  !!send && (isLiveOffer(send) || send.state === "refused");

/**
 * A device as a one-click (or one-drop) send target, on the Transfer page and in Quick Send.
 * An offline desktop still takes files: the send waits until it is online. A desktop that
 * removed this one takes nothing, stays focusable and says why on a click.
 */
export function DeviceTile({
  t,
  locale,
  device,
  presence,
  send,
  transfers = [],
  starting,
  armed,
  dropHover,
  busy,
  onSend,
  menuItems = [],
}: {
  t: Dictionary;
  locale: SupportedLocale;
  device: TrustedDevice;
  presence: DevicePresence | undefined;
  /** The send to this desktop under way or just ended (`liveSendFor`). */
  send?: OutgoingOffer;
  /** Transfer rows, for the percentage of an accepted send. */
  transfers?: readonly TransferProgressEvent[];
  /** This window's own request to send, before the core answered. */
  starting?: DeviceSend;
  /** Files are chosen: a click sends them. */
  armed: boolean;
  /** Dragged files are over this tile. */
  dropHover?: boolean;
  /** Something else is running that this tile has to wait for. */
  busy?: boolean;
  onSend: () => void;
  /** Right click, ⇧F10, or a click while a send is live. */
  menuItems?: MenuItem[];
}) {
  const ref = useRef<HTMLButtonElement>(null);
  const { menu, open: openMenu } = useContextMenu(
    ref,
    menuItems,
    fmt(t.tileMenuLabel, { name: device.name }),
  );
  const Icon = platformIcon(device.platform);
  const phone = isPhone(device);
  const removedThere = !!presence?.not_trusted_back;
  const usable = !removedThere && !busy;
  const status = phone ? null : sendStatus(send, transfers, preparingFor(transfers, device.id));
  const line = deviceLine(
    t,
    (iso) => relativeTime(locale, iso),
    device,
    presence,
    null,
    (kind) => channelLabel(t, kind),
    true,
  );

  const statusLine = startingLine(t, starting, status, phone) ??
    (status ? (
      <TileSendLine t={t} status={status} />
    ) : (
      <>
        {line.tone !== "none" && <StatusDot tone={line.tone} />}
        <span className="lt-truncate">{line.text}</span>
      </>
    ));

  const hint = phone
    ? fmt(t.devicePhoneQueueHint, { name: device.name })
    : removedThere
      ? fmt(t.peopleRemovedThereNotice, { name: device.name })
      : fmt(t.deviceSendHint, { name: device.name });
  const statusText = status ? statusLabel(t, status) : line.text;

  return (
    <>
      <button
        ref={ref}
        type="button"
        className="lt-tile"
        aria-label={fmt(t.peopleTileLabel, { name: device.name, status: statusText })}
        aria-disabled={!usable || undefined}
        aria-busy={starting?.kind === "sending" || status?.kind === "preparing" || undefined}
        data-armed={armed && usable}
        data-drop={dropHover || undefined}
        data-drop-target={usable ? deviceDropTarget(device.id) : undefined}
        title={hint}
        onClick={() => {
          if (removedThere) announce(hint);
          else if (clickOpensMenu(send) && menuItems.length > 0) openMenu();
          else if (usable) onSend();
        }}
      >
        <Icon aria-hidden />
        <span className="lt-tile-name lt-truncate">{device.name}</span>
        <span className="lt-tile-status">{statusLine}</span>
        {status?.kind === "transferring" && <TileProgress percent={status.percent} />}
      </button>
      {menu}
    </>
  );
}

/** The status as words, for the accessible name. */
export function statusLabel(t: Dictionary, status: SendStatus): string {
  switch (status.kind) {
    case "preparing":
      return status.percent === null
        ? t.peoplePreparing
        : fmt(t.peoplePreparingPercent, { n: status.percent });
    case "transferring":
      return `${status.percent}%`;
    case "delivered":
      return t.peopleDelivered;
    case "refused":
      return t.peopleNotAccepted;
    case "queued":
      return t.peopleWhenOnline;
    case "waiting":
      return t.peopleWaiting;
    case "connecting":
      return t.peopleConnecting;
    case "failed":
      return t.peopleTheirDownloadFailed;
  }
}
