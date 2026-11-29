import { Laptop, Monitor, Plus } from "lucide-react";
import { deviceDropTarget } from "@/components/DeviceTile";
import {
  Group,
  IconTile,
  PushButton,
  Row,
  Section,
  StatusDot,
  Toolbar,
} from "@/components/ui/primitives";
import { dictionaries, fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { canReceiveNow, deviceStatus, hostPlatformLabel, platformIcon } from "@/lib/present";
import {
  api,
  type AppBootstrapState,
  type AppEvent,
  type BridgeStatus,
  type Invite,
  type PhonePairing,
  type ShortcutCredentials,
  type TrustedDevice,
} from "@/lib/tauri";
import type { SettingsCategory } from "@/pages/SettingsPage";
import type { CoreData } from "@/state/core-data";
import { AddDevice } from "./devices/AddDevice";
import { DeviceDetail } from "./devices/DeviceDetail";
import type { IosSetupView } from "./devices/IosSetupGuide";

export type DeviceSelection = { kind: "self" } | { kind: "add" } | { kind: "device"; id: string };

/** What the Devices page is showing. Kept above the page, so it survives a visit elsewhere. */
export interface DevicesView {
  /** `null`: nothing chosen yet, which shows the first trusted device (or this one). */
  selection: DeviceSelection | null;
  /** Text of the "other computer's invite" field; an invite pasted on any page lands here. */
  pendingCode: string;
  /** This computer's invite on screen (one use, ten minutes). */
  invite: Invite | null;
  /** The phone pairing code on screen, the name it was asked for, and whether it ran out. */
  pairing: { code: PhonePairing; name: string; expired: boolean } | null;
  /** Credentials made for an iOS Shortcut. Shown once, so leaving the page must not drop them. */
  shortcut: ShortcutCredentials | null;
  /** The "Add iOS Shortcuts" guide, while it is open. */
  ios: IosSetupView | null;
}

export const INITIAL_DEVICES_VIEW: DevicesView = {
  selection: null,
  pendingCode: "",
  invite: null,
  pairing: null,
  shortcut: null,
  ios: null,
};

/**
 * How the invite or the pairing code on screen ended, from a core event: the view without
 * it, the device it added (to show it) and what to announce. `null` when the event is not
 * about either of them.
 */
export function devicesViewAfter(
  view: DevicesView,
  event: AppEvent,
  t: Dictionary,
): { patch: Partial<DevicesView>; added?: TrustedDevice; message?: string } | null {
  if (event.event === "invite_accepted" && view.invite?.id === event.invite_id) {
    const { peer } = event;
    if (peer.kind !== "device") {
      return { patch: { invite: null }, message: fmt(t.inviteAddedPerson, { name: peer.name }) };
    }
    const { kind: _kind, ...device } = peer;
    return { patch: { invite: null }, added: device, message: fmt(t.inviteUsed, { name: device.name }) };
  }
  if (event.event === "phone_pairing" && view.pairing?.code.pairing_id === event.pairing_id) {
    const { outcome } = event;
    switch (outcome.state) {
      case "paired":
        return {
          patch: { pairing: null },
          added: outcome.device,
          message: fmt(t.pairConnected, { name: outcome.device.name }),
        };
      case "expired":
        return { patch: { pairing: { ...view.pairing, expired: true } }, message: t.pairExpired };
      // Withdrawn here, or replaced by a newer code that is already on screen.
      case "cancelled":
      case "replaced":
        return { patch: { pairing: null } };
    }
  }
  if (
    event.event === "phone_first_seen" &&
    view.ios?.credentials?.device.id === event.device_id &&
    !view.ios.connected
  ) {
    return {
      patch: { ios: { ...view.ios, connected: true } },
      message: fmt(t.iosConnectedNote, { name: view.ios.credentials.device.name }),
    };
  }
  return null;
}

export function DevicesPage({
  locale,
  state,
  data,
  view,
  onViewChange,
  dropHover,
  onOpenShareLink,
  onOpenSettings,
}: {
  locale: SupportedLocale;
  state: AppBootstrapState;
  data: CoreData;
  view: DevicesView;
  onViewChange: (patch: Partial<DevicesView>) => void;
  /** Files are dragged over the window: `null` anywhere, or the drop target under them. */
  dropHover: string | null | undefined;
  onOpenShareLink: (link: string) => void;
  onOpenSettings: (category: SettingsCategory) => void;
}) {
  const t = dictionaries[locale];
  const { devices, presence } = data;
  const { platform } = state;
  const deviceName = state.config.device_name;

  const selection: DeviceSelection =
    view.selection ?? (devices[0] ? { kind: "device", id: devices[0].id } : { kind: "self" });
  const select = (next: DeviceSelection) => onViewChange({ selection: next });
  const selectedDevice =
    selection.kind === "device" ? devices.find((d) => d.id === selection.id) : undefined;
  const SelfIcon = platform === "macos" ? Laptop : Monitor;

  return (
    <div className="lt-page">
      <Toolbar title={t.navDevices}>
        <PushButton onClick={() => select({ kind: "add" })}>
          <Plus className="h-3.5 w-3.5" strokeWidth={2} aria-hidden />
          {t.addDevice}
        </PushButton>
      </Toolbar>

      <div className="lt-split">
        {/* Navigation between detail views, like the Settings categories: plain buttons, the
            current one marked, headings as headings. */}
        <nav className="lt-split-list" aria-label={t.navDevices}>
          <h3 className="lt-caption">{t.thisDevice}</h3>
          <button
            type="button"
            aria-current={selection.kind === "self" ? "true" : undefined}
            className="lt-list-item"
            onClick={() => select({ kind: "self" })}
          >
            <SelfIcon strokeWidth={1.6} aria-hidden />
            <div className="lt-list-item-main">
              <div className="lt-truncate">{deviceName}</div>
              {/* The caption above already says "this device"; say what kind it is. */}
              <div className="lt-list-item-sub">{hostPlatformLabel(t, platform)}</div>
            </div>
          </button>

          <h3 className="lt-caption">{t.devicesTitle}</h3>
          {devices.length === 0 && <p className="lt-split-list-note">{t.devicesEmptyDesc}</p>}
          {devices.map((device) => {
            const Icon = platformIcon(device.platform);
            const st = deviceStatus(t, locale, device, presence[device.id]);
            const target = deviceDropTarget(device.id);
            return (
              <button
                key={device.id}
                type="button"
                aria-current={
                  selection.kind === "device" && selection.id === device.id ? "true" : undefined
                }
                className="lt-list-item"
                // Files dropped on a device that can take them now are sent to it.
                data-drop-target={canReceiveNow(device, presence[device.id]) ? target : undefined}
                data-drop={dropHover === target || undefined}
                onClick={() => select({ kind: "device", id: device.id })}
              >
                <Icon strokeWidth={1.6} aria-hidden />
                <div className="lt-list-item-main">
                  <div className="lt-truncate">{device.name}</div>
                  <div className="lt-list-item-sub">
                    <StatusDot tone={st.tone} />
                    <span className="lt-truncate">{st.text}</span>
                  </div>
                </div>
              </button>
            );
          })}
        </nav>

        <div className="lt-split-detail">
          <div className="lt-column">
            {selection.kind === "add" ? (
              <AddDevice
                t={t}
                locale={locale}
                view={view}
                onViewChange={onViewChange}
                bridge={data.bridge}
                data={data}
                onAdded={(device) => select({ kind: "device", id: device.id })}
                onOpenShareLink={onOpenShareLink}
                onOpenBridgeSettings={() => onOpenSettings("advanced")}
              />
            ) : selection.kind === "device" && selectedDevice ? (
              <DeviceDetail
                key={selectedDevice.id}
                t={t}
                locale={locale}
                device={selectedDevice}
                presence={presence[selectedDevice.id]}
                outbox={data.outbox}
                dropHover={dropHover === deviceDropTarget(selectedDevice.id)}
                data={data}
                onRemoved={() => select({ kind: "self" })}
                onRelink={async (device) => {
                  const code = await api.relinkPhone(device.id);
                  onViewChange({
                    selection: { kind: "add" },
                    pairing: { code, name: device.name, expired: false },
                    shortcut: null,
                  });
                }}
              />
            ) : (
              <SelfDetail
                t={t}
                name={deviceName}
                icon={SelfIcon}
                platform={platform}
                bridge={data.bridge}
                onAddDevice={() => select({ kind: "add" })}
              />
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

function SelfDetail({
  t,
  name,
  icon,
  platform,
  bridge,
  onAddDevice,
}: {
  t: Dictionary;
  name: string;
  icon: typeof Laptop;
  platform: string;
  bridge: BridgeStatus | null;
  onAddDevice: () => void;
}) {
  // Idle: on, and starts when a phone is paired. Only "off" and "failed" keep phones out.
  const bridgeUsable = bridge !== null && (bridge.state === "running" || bridge.state === "idle");
  return (
    <>
      <div className="lt-detail-head">
        <IconTile icon={icon} size="lg" />
        <div className="min-w-0">
          <h3 className="lt-detail-title lt-truncate">{name}</h3>
          <div className="lt-list-item-sub">
            {hostPlatformLabel(t, platform)} · {t.thisDeviceSub}
          </div>
        </div>
      </div>
      <Section title={t.deviceCodeTitle} note={t.deviceCodeNote}>
        <Group>
          <Row label={t.addDevice}>
            <PushButton onClick={onAddDevice}>{t.inviteCreate}</PushButton>
          </Row>
        </Group>
      </Section>
      <Section title={t.iosAccessTitle}>
        <Group>
          <Row label={t.iosAccessLabel} description={t.iosAccessDesc}>
            <span className="lt-secondary inline-flex items-center gap-1.5">
              <StatusDot tone={bridgeUsable ? "ok" : "off"} />
              {bridgeUsable ? t.bridgeReady : t.bridgeOff}
            </span>
          </Row>
        </Group>
      </Section>
    </>
  );
}
