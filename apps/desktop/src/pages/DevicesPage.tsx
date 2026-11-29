import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { Check, Copy, Laptop, Monitor, Plus, Smartphone, X } from "lucide-react";
import {
  Field,
  Group,
  IconButton,
  IconTile,
  PushButton,
  Row,
  Section,
  Segmented,
  StatusDot,
  Toggle,
  Toolbar,
} from "@/components/ui/primitives";
import {
  api,
  isTauri,
  type DevicePresence,
  type OutboxItem,
  type PairingInfo,
  type TrustedDevice,
} from "@/lib/tauri";
import { dictionaries, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { formatBytes } from "@/lib/utils";
import {
  canPushTo,
  channelLabel,
  deviceStatus,
  fileIcon,
  isPhone,
  platformIcon,
  platformLabel,
  relativeTime,
} from "@/lib/present";

const DEVICE_CODE_PREFIX = "lightning://device/";

type Selection = { kind: "self" } | { kind: "add" } | { kind: "device"; id: string };

export function DevicesPage({
  locale,
  deviceName,
  platform,
  bridgePort,
  devices,
  presence,
  intent,
  onIntentHandled,
  onRefresh,
}: {
  locale: SupportedLocale;
  deviceName: string;
  platform: string;
  bridgePort: number | null;
  devices: TrustedDevice[];
  presence: Record<string, DevicePresence>;
  intent: "add" | null;
  onIntentHandled: () => void;
  onRefresh: () => Promise<void> | void;
}) {
  const t = dictionaries[locale];
  const [selection, setSelection] = useState<Selection>(
    devices[0] ? { kind: "device", id: devices[0].id } : { kind: "self" },
  );
  const [pastedCode, setPastedCode] = useState("");

  useEffect(() => {
    if (intent === "add") {
      setSelection({ kind: "add" });
      onIntentHandled();
    }
  }, [intent, onIntentHandled]);

  // Pasting a device code anywhere on this page goes straight to "add device".
  useEffect(() => {
    function onPaste(e: ClipboardEvent) {
      const target = e.target as HTMLElement | null;
      if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA")) return;
      const text = e.clipboardData?.getData("text").trim() ?? "";
      if (!text.startsWith(DEVICE_CODE_PREFIX)) return;
      e.preventDefault();
      setPastedCode(text);
      setSelection({ kind: "add" });
    }
    window.addEventListener("paste", onPaste);
    return () => window.removeEventListener("paste", onPaste);
  }, []);

  const selectedDevice =
    selection.kind === "device" ? devices.find((d) => d.id === selection.id) : undefined;
  const SelfIcon = platform === "macos" ? Laptop : Monitor;

  return (
    <div className="lt-page">
      <Toolbar title={t.navDevices}>
        <PushButton onClick={() => setSelection({ kind: "add" })}>
          <Plus className="h-3.5 w-3.5" strokeWidth={2} />
          {t.addDevice}
        </PushButton>
      </Toolbar>

      <div className="lt-split" style={{ borderTop: "var(--hl) solid var(--hair)" }}>
        <div className="lt-split-list" role="listbox" aria-label={t.navDevices}>
          <div className="lt-caption" style={{ paddingTop: 10 }}>
            {t.thisDevice}
          </div>
          <button
            type="button"
            role="option"
            aria-selected={selection.kind === "self"}
            className="lt-list-item"
            onClick={() => setSelection({ kind: "self" })}
          >
            <SelfIcon strokeWidth={1.6} />
            <div className="lt-list-item-main">
              <div className="lt-truncate">{deviceName}</div>
              <div className="lt-list-item-sub">
                <StatusDot tone="ok" />
                {t.thisDeviceSub}
              </div>
            </div>
          </button>

          <div className="lt-caption">{t.devicesTitle}</div>
          {devices.length === 0 && (
            <p
              className="lt-secondary lt-small"
              style={{ padding: "2px 8px 8px", lineHeight: 1.5 }}
            >
              {t.devicesEmptyDesc}
            </p>
          )}
          {devices.map((device) => {
            const Icon = platformIcon(device.platform);
            const st = deviceStatus(t, locale, device, presence[device.id]);
            return (
              <button
                key={device.id}
                type="button"
                role="option"
                aria-selected={selection.kind === "device" && selection.id === device.id}
                className="lt-list-item"
                onClick={() => setSelection({ kind: "device", id: device.id })}
              >
                <Icon strokeWidth={1.6} />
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
        </div>

        <div className="lt-split-detail">
          <div className="lt-column">
            {selection.kind === "add" ? (
              <AddDevice
                t={t}
                initialCode={pastedCode}
                onDevicesChanged={onRefresh}
                onPaired={async (d) => {
                  setPastedCode("");
                  await onRefresh();
                  setSelection({ kind: "device", id: d.id });
                }}
              />
            ) : selection.kind === "device" && selectedDevice ? (
              <DeviceDetail
                key={selectedDevice.id}
                t={t}
                locale={locale}
                device={selectedDevice}
                presence={presence[selectedDevice.id]}
                onRemoved={async () => {
                  setSelection({ kind: "self" });
                  await onRefresh();
                }}
                onChanged={onRefresh}
              />
            ) : (
              <SelfDetail
                t={t}
                name={deviceName}
                icon={SelfIcon}
                platform={platform}
                bridgePort={bridgePort}
              />
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

function CopyButton({ t, value }: { t: Dictionary; value: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <IconButton
      aria-label={t.copyValue}
      title={copied ? t.copied : t.copyValue}
      onClick={async () => {
        await navigator.clipboard.writeText(value);
        setCopied(true);
        setTimeout(() => setCopied(false), 1400);
      }}
    >
      {copied ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
    </IconButton>
  );
}

function useDeviceCode() {
  const [code, setCode] = useState("");
  useEffect(() => {
    api.getDeviceCode().then(setCode);
  }, []);
  return code;
}

function DeviceDetail({
  t,
  locale,
  device,
  presence,
  onRemoved,
  onChanged,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  device: TrustedDevice;
  presence: DevicePresence | undefined;
  onRemoved: () => void;
  onChanged: () => void;
}) {
  const Icon = platformIcon(device.platform);
  const st = deviceStatus(t, locale, device, presence);
  const desktop = canPushTo(device);
  const [autoAccept, setAutoAccept] = useState(device.auto_accept_files);
  const [syncClipboard, setSyncClipboard] = useState(device.sync_clipboard);
  const [confirmRemove, setConfirmRemove] = useState(false);

  async function save(nextAccept: boolean, nextSync: boolean) {
    setAutoAccept(nextAccept);
    setSyncClipboard(nextSync);
    await api.setDeviceOptions(device.id, nextAccept, nextSync);
    onChanged();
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
          <div className="lt-detail-title lt-truncate">{device.name}</div>
          <div className="lt-list-item-sub" style={{ marginTop: 4 }}>
            <StatusDot tone={st.tone} />
            {statusLine}
          </div>
        </div>
      </div>

      {isPhone(device) && <PhoneOutbox t={t} device={device} />}

      <Section title={t.trustTitle} note={t.devicesSubtitle}>
        <Group>
          {desktop && (
            <Row label={t.trustAutoAccept} description={t.trustAutoAcceptDesc}>
              <Toggle
                label={t.trustAutoAccept}
                checked={autoAccept}
                onChange={(v) => save(v, syncClipboard)}
              />
            </Row>
          )}
          <Row label={t.trustClipboard} description={t.trustClipboardDesc}>
            <Toggle
              label={t.trustClipboard}
              checked={syncClipboard}
              onChange={(v) => save(autoAccept, v)}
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
          <Row label={t.removeDevice} description={t.removeDeviceDesc}>
            {confirmRemove ? (
              <>
                <PushButton onClick={() => setConfirmRemove(false)}>{t.cancel}</PushButton>
                <PushButton
                  className="lt-btn-danger"
                  onClick={async () => {
                    await api.removeDevice(device.id);
                    onRemoved();
                  }}
                >
                  {t.confirmRemove}
                </PushButton>
              </>
            ) : (
              <PushButton className="lt-btn-danger" onClick={() => setConfirmRemove(true)}>
                {t.removeDeviceBtn}
              </PushButton>
            )}
          </Row>
        </Group>
      </Section>
    </>
  );
}

function SelfDetail({
  t,
  name,
  icon,
  platform,
  bridgePort,
}: {
  t: Dictionary;
  name: string;
  icon: typeof Laptop;
  platform: string;
  bridgePort: number | null;
}) {
  const code = useDeviceCode();
  return (
    <>
      <div className="lt-detail-head">
        <IconTile icon={icon} size="lg" />
        <div className="min-w-0">
          <div className="lt-detail-title lt-truncate">{name}</div>
          <div className="lt-list-item-sub" style={{ marginTop: 4 }}>
            {platform === "macos" ? t.platformMac : t.platformWindows} · {t.thisDeviceSub}
          </div>
        </div>
      </div>
      <Section title={t.deviceCodeTitle} note={t.deviceCodeNote}>
        <Group>
          <div className="lt-row">
            <span className="lt-mono lt-secondary lt-truncate lt-selectable flex-1">{code}</span>
            <CopyButton t={t} value={code} />
          </div>
        </Group>
      </Section>
      <Section title={t.iosAccessTitle}>
        <Group>
          <Row label={t.iosAccessLabel} description={t.iosAccessDesc}>
            <span className="lt-secondary inline-flex items-center gap-1.5">
              <StatusDot tone={bridgePort ? "ok" : "off"} />
              {bridgePort ? t.bridgeReady : t.bridgeOff}
            </span>
          </Row>
        </Group>
      </Section>
    </>
  );
}

function AddDevice({
  t,
  initialCode,
  onPaired,
  onDevicesChanged,
}: {
  t: Dictionary;
  initialCode: string;
  onPaired: (device: TrustedDevice) => void;
  onDevicesChanged: () => Promise<void> | void;
}) {
  const myCode = useDeviceCode();
  const [code, setCode] = useState(initialCode);
  const [pairError, setPairError] = useState<string | null>(null);
  const [phoneKind, setPhoneKind] = useState<"ios" | "android">("android");
  const [phoneName, setPhoneName] = useState("");
  const [phoneError, setPhoneError] = useState<string | null>(null);
  const [pairing, setPairing] = useState<PairingInfo | null>(null);
  const [linkIndex, setLinkIndex] = useState(0);

  useEffect(() => setCode(initialCode), [initialCode]);

  async function pairDesktop() {
    if (!code.trim()) return;
    setPairError(null);
    try {
      onPaired(await api.pairDesktop(code.trim()));
    } catch (e) {
      setPairError(String(e));
    }
  }

  async function pairPhone() {
    setPhoneError(null);
    const fallbackName = phoneKind === "ios" ? t.phoneKindIos : t.phoneKindAndroid;
    try {
      const info = await api.pairBridgeDevice(phoneName.trim() || fallbackName, phoneKind);
      setPairing(info);
      setLinkIndex(0);
      await onDevicesChanged();
    } catch (e) {
      setPhoneError(String(e));
    }
  }

  const address = pairing
    ? `${pairing.tls_enabled ? "https" : "http"}://${pairing.local_host_hint}:${pairing.bridge_port}`
    : "";
  const link = pairing?.pair_links[linkIndex] ?? pairing?.pair_links[0];

  return (
    <>
      <div className="lt-detail-head">
        <IconTile icon={Plus} size="lg" />
        <div className="min-w-0">
          <div className="lt-detail-title">{t.addDevice}</div>
          <div className="lt-list-item-sub" style={{ marginTop: 4 }}>
            {t.addDeviceSub}
          </div>
        </div>
      </div>

      <Section
        title={t.addComputerTitle}
        note={pairError ? <span className="lt-danger-text">{pairError}</span> : t.addComputerNote}
      >
        <Group>
          <Row label={t.myCodeLabel}>
            <span className="lt-mono lt-secondary lt-truncate" style={{ maxWidth: 220 }}>
              {myCode}
            </span>
            <CopyButton t={t} value={myCode} />
          </Row>
          <Row label={t.theirCodeLabel}>
            <Field
              style={{ width: 220 }}
              placeholder={t.theirCodePlaceholder}
              value={code}
              onChange={(e) => setCode(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && pairDesktop()}
            />
            <PushButton variant="primary" disabled={!code.trim()} onClick={pairDesktop}>
              {t.addBtn}
            </PushButton>
          </Row>
        </Group>
      </Section>

      <Section
        title={t.iosPairingTitle}
        note={
          phoneError ? (
            <span className="lt-danger-text">{phoneError}</span>
          ) : pairing ? (
            t.tokenNotice
          ) : (
            t.iosPairingDesc
          )
        }
      >
        <Group>
          <Row label={t.deviceKind}>
            <Segmented
              value={phoneKind}
              options={[
                { value: "android", label: t.phoneKindAndroid },
                { value: "ios", label: t.phoneKindIos },
              ]}
              onChange={setPhoneKind}
            />
          </Row>
          <Row
            label={t.deviceName}
            leading={<Smartphone className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.6} />}
          >
            <Field
              style={{ width: 160 }}
              placeholder={t.iosNamePlaceholder}
              value={phoneName}
              onChange={(e) => setPhoneName(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && pairPhone()}
            />
            <PushButton variant={pairing ? "default" : "primary"} onClick={pairPhone}>
              {t.pairIosBtn}
            </PushButton>
          </Row>
        </Group>
      </Section>

      {pairing && link && (
        <Section title={t.pairScanTitle} note={t.pairScanNote}>
          <Group>
            <div className="lt-qr-wrap">
              {/* SVG generated by our own Rust core from the pairing URL. */}
              <div
                className="lt-qr"
                role="img"
                aria-label={t.pairScanTitle}
                dangerouslySetInnerHTML={{ __html: link.qr_svg }}
              />
            </div>
            <Row label={t.pairOtherAddress}>
              {pairing.pair_links.length > 1 ? (
                <Segmented
                  value={String(linkIndex)}
                  options={pairing.pair_links.map((l, i) => ({
                    value: String(i),
                    label: l.address,
                  }))}
                  onChange={(v) => setLinkIndex(Number(v))}
                />
              ) : (
                <span className="lt-mono lt-secondary lt-selectable">{link.address}</span>
              )}
            </Row>
          </Group>
        </Section>
      )}

      {pairing && (
        <Section>
          <Group>
            <details className="lt-disclosure" open={pairing.device.platform === "ios"}>
              <summary className="lt-row">
                <div className="lt-row-main">
                  <div>{t.pairShortcutDetails}</div>
                  <div className="lt-row-desc">{t.pairShortcutNote}</div>
                </div>
              </summary>
              <PairValue t={t} label={t.pairAddress} value={address} />
              {pairing.tls_fingerprint && (
                <PairValue t={t} label={t.pairFingerprint} value={pairing.tls_fingerprint} />
              )}
              <PairValue t={t} label={t.pairToken} value={pairing.bearer_token} />
              <PairValue t={t} label={t.pairDeviceKey} value={pairing.device_key_hex} />
            </details>
          </Group>
        </Section>
      )}
    </>
  );
}

function PairValue({ t, label, value }: { t: Dictionary; label: string; value: string }) {
  return (
    <Row label={label} indent>
      <span className="lt-mono lt-secondary lt-truncate lt-selectable" style={{ maxWidth: 240 }}>
        {value}
      </span>
      <CopyButton t={t} value={value} />
    </Row>
  );
}

/** Files queued for a phone. The phone fetches them from the bridge page when the user taps. */
function PhoneOutbox({ t, device }: { t: Dictionary; device: TrustedDevice }) {
  const [items, setItems] = useState<OutboxItem[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    api.listOutbox().then((all) => alive && setItems(all));
    const unlisten = api.onCoreEvent((ev) => {
      if (ev.event === "outbox_updated") setItems(ev.items);
    });
    return () => {
      alive = false;
      unlisten.then((off) => off());
    };
  }, []);

  async function send(folder: boolean) {
    if (!isTauri() || busy) return;
    const selected = await open({ multiple: !folder, directory: folder });
    if (!selected) return;
    const paths = Array.isArray(selected) ? selected : [selected];
    setBusy(true);
    setError(null);
    try {
      await api.queueForPhone(device.id, paths);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  const mine = items.filter((i) => i.target_device_id === device.id);

  return (
    <Section
      title={t.outboxTitle}
      note={error ? <span className="lt-danger-text">{error}</span> : t.outboxNote}
    >
      <Group>
        {mine.length === 0 && <Row label={<span className="lt-secondary">{t.outboxEmpty}</span>} />}
        {mine.map((item) => {
          const Icon = fileIcon(item.name);
          const state =
            item.downloads === 0
              ? t.outboxWaiting
              : item.downloads === 1
                ? t.outboxDownloaded
                : t.outboxDownloadedTimes.replace("{n}", String(item.downloads));
          return (
            <Row
              key={item.id}
              leading={<Icon className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.5} />}
              label={item.name}
              description={`${formatBytes(item.size_bytes)} · ${state}`}
            >
              <IconButton
                aria-label={t.outboxRemove}
                title={t.outboxRemove}
                onClick={() => api.removeOutboxItem(item.id)}
              >
                <X className="h-3.5 w-3.5" />
              </IconButton>
            </Row>
          );
        })}
        <div className="lt-row" style={{ justifyContent: "flex-end", gap: 8 }}>
          <PushButton disabled={busy} onClick={() => send(true)}>
            {t.outboxSendFolder}
          </PushButton>
          <PushButton variant="primary" disabled={busy} onClick={() => send(false)}>
            {t.outboxSendFiles}
          </PushButton>
        </div>
      </Group>
    </Section>
  );
}
