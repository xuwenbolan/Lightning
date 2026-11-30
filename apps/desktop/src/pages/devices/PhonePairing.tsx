import { useState } from "react";
import { Loader2, Smartphone } from "lucide-react";
import { CopyButton } from "@/components/CopyButton";
import { ErrorText } from "@/components/ErrorText";
import {
  ConfirmButton,
  Field,
  Group,
  PushButton,
  Row,
  Section,
  Segmented,
  Select,
} from "@/components/ui/primitives";
import { toErrorCode } from "@/lib/errors";
import { useAction } from "@/lib/hooks";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { api, type BridgeStatus, type TrustedDevice } from "@/lib/tauri";
import { svgDataUrl } from "@/lib/qr";
import { isImeEnter } from "@/lib/utils";
import { cleanDeviceName, DEVICE_NAME_MAX } from "@/lib/validate";
import type { CoreData } from "@/state/core-data";
import type { PeopleView } from "../people/view";

type PhoneKind = "ios" | "android";
let lastPhoneKind: PhoneKind = "android";

/**
 * Adding a phone: a one-time pairing code shown as a QR (lane C's flow), or credentials for an
 * iOS Shortcut. Nothing is created until the phone uses the code. The code lives in
 * `PeopleView`, so the sheet hosting this hears how it ends (`peopleViewAfter`).
 */
export function PhonePairing({
  t,
  locale,
  view,
  onViewChange,
  bridge,
  data,
  onAdded,
  onOpenBridgeSettings,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  view: PeopleView;
  onViewChange: (patch: Partial<PeopleView>) => void;
  /** What the LAN bridge is doing; null while not known yet. */
  bridge: BridgeStatus | null;
  data: Pick<CoreData, "deviceChanged">;
  /** A device was added: show it. */
  onAdded: (device: TrustedDevice) => void;
  onOpenBridgeSettings: () => void;
}) {
  // Remembered for the session: closing the iPhone guide comes back to iPhone, not Android.
  const [phoneKind, setPhoneKindState] = useState<PhoneKind>(lastPhoneKind);
  const setPhoneKind = (kind: PhoneKind) => {
    lastPhoneKind = kind;
    setPhoneKindState(kind);
  };
  const [phoneName, setPhoneName] = useState("");
  const [linkIndex, setLinkIndex] = useState(0);
  const { pairing, shortcut } = view;
  const time = (iso: string) =>
    new Date(iso).toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" });

  const typedName = cleanDeviceName(phoneName);
  const phoneLabel = typedName ?? (phoneKind === "ios" ? t.phoneKindIos : t.phoneKindAndroid);
  const pairPhone = useAction(async () => {
    // A blank name: the phone's own name is used when it claims the code.
    const issued = await api.startPhonePairing(typedName ?? "", phoneKind);
    setLinkIndex(0);
    setPhoneName("");
    onViewChange({ pairing: { code: issued, name: phoneLabel, expired: false }, shortcut: null });
  });
  const newCode = useAction(async () => {
    if (!pairing) return;
    // A code that re-links a paired phone is renewed for that same phone.
    const relinks = pairing.code.device_id;
    const issued = relinks
      ? await api.relinkPhone(relinks)
      : await api.startPhonePairing(pairing.name, phoneKind);
    setLinkIndex(0);
    onViewChange({ pairing: { ...pairing, code: issued, expired: false } });
  });
  const cancelPairing = useAction(async () => {
    if (!pairing) return;
    if (!pairing.expired) await api.cancelPhonePairing(pairing.code.pairing_id);
    onViewChange({ pairing: null });
  });
  const createShortcut = useAction(async () => {
    const credentials = await api.createShortcutCredentials(typedName ?? "");
    data.deviceChanged(credentials.device);
    setPhoneName("");
    onViewChange({ shortcut: credentials, pairing: null });
  });
  const startIosSetup = useAction(async () => {
    const setup = await api.startIosSetup();
    // A pairing code on screen is withdrawn: one phone flow at a time.
    if (pairing && !pairing.expired) {
      void api.cancelPhonePairing(pairing.code.pairing_id).catch(() => {});
    }
    setPhoneName("");
    onViewChange({
      ios: { setup, name: typedName ?? "", credentials: null, connected: false, page: null },
      pairing: null,
      shortcut: null,
    });
  });
  const restartBridge = useAction(async () => {
    await api.restartBridge();
  });

  const link = pairing
    ? (pairing.code.pair_links[linkIndex] ?? pairing.code.pair_links[0])
    : undefined;
  const bridgeFailed = bridge?.state === "failed" ? bridge : null;
  const phoneProblem =
    pairPhone.problem ??
    startIosSetup.problem ??
    createShortcut.problem ??
    restartBridge.problem ??
    (bridgeFailed && { code: toErrorCode(bridgeFailed.code), detail: bridgeFailed.message });
  const pairingProblem = newCode.problem ?? cancelPairing.problem;

  return (
    <>
      {bridge?.state === "disabled" ? (
        // Without the local network service there is nothing for a phone to connect to.
        <Section title={t.iosPairingTitle} note={t.iosPairingDesc}>
          <Group>
            <Row label={t.bridgeOff} description={t.bridgeOffPairHint}>
              <PushButton onClick={onOpenBridgeSettings}>{t.noticeOpenSettings}</PushButton>
            </Row>
          </Group>
        </Section>
      ) : shortcut ? (
        <Section
          title={t.pairShortcutDetails}
          note={fmt(t.pairShortcutCreated, { name: shortcut.device.name })}
        >
          <Group>
            {shortcut.addresses[0] && (
              <PairValue t={t} label={t.pairAddress} value={shortcut.addresses[0]} />
            )}
            {shortcut.tls_fingerprint && (
              <PairValue
                t={t}
                label={t.pairFingerprint}
                description={t.pairFingerprintDesc}
                value={shortcut.tls_fingerprint}
              />
            )}
            <PairValue t={t} label={t.pairToken} value={shortcut.bearer_token} />
            <PairValue t={t} label={t.pairDeviceKey} value={shortcut.device_key_hex} />
            <Row label={shortcut.device.name}>
              <PushButton
                onClick={() => {
                  const device = shortcut.device;
                  onViewChange({ shortcut: null });
                  onAdded(device);
                }}
              >
                {t.pairDone}
              </PushButton>
            </Row>
          </Group>
        </Section>
      ) : !pairing ? (
        <Section
          title={t.iosPairingTitle}
          note={phoneProblem ? <ErrorText t={t} problem={phoneProblem} /> : t.iosPairingDesc}
        >
          <Group>
            {bridgeFailed && (
              <Row label={t.bridgeFailedTitle}>
                <PushButton disabled={restartBridge.pending} onClick={() => restartBridge.run()}>
                  {t.tryAgain}
                </PushButton>
              </Row>
            )}
            <Row label={t.deviceKind}>
              <Segmented
                label={t.deviceKind}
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
                width="sm"
                aria-label={t.deviceName}
                maxLength={DEVICE_NAME_MAX}
                placeholder={t.iosNamePlaceholder}
                value={phoneName}
                onChange={(e) => setPhoneName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !isImeEnter(e)) void pairPhone.run();
                }}
              />
              <PushButton
                variant="primary"
                disabled={pairPhone.pending}
                onClick={() => pairPhone.run()}
              >
                {pairPhone.pending ? t.adding : t.pairIosBtn}
              </PushButton>
            </Row>
            {phoneKind === "ios" && (
              <Row label={t.iosSetupEntry} description={t.iosSetupEntryDesc}>
                <PushButton
                  disabled={startIosSetup.pending}
                  onClick={() => startIosSetup.run()}
                >
                  {t.iosSetupStart}
                </PushButton>
              </Row>
            )}
            {phoneKind === "ios" && (
              <details className="lt-disclosure">
                <summary className="lt-row">
                  <div className="lt-row-main">
                    <div>{t.pairShortcutDetails}</div>
                    <div className="lt-row-desc">{t.pairShortcutNote}</div>
                  </div>
                </summary>
                <Row label={phoneLabel} indent>
                  <PushButton
                    disabled={createShortcut.pending}
                    onClick={() => createShortcut.run()}
                  >
                    {t.pairCreateShortcut}
                  </PushButton>
                </Row>
              </details>
            )}
          </Group>
        </Section>
      ) : (
        <Section
          title={t.pairScanTitle}
          note={pairingProblem ? <ErrorText t={t} problem={pairingProblem} /> : t.pairScanNote}
        >
          <Group>
            {link && !pairing.expired && (
              <div className="lt-qr-wrap">
                {/* An image, not inline markup: no HTML sink, and the CSP allows data: images. */}
                <img className="lt-qr" src={svgDataUrl(link.qr_svg)} alt={t.pairScanTitle} />
              </div>
            )}
            {link && !pairing.expired && (
              <Row
                label={t.pairOtherAddress}
                description={pairing.code.pair_links.length > 1 ? t.pairAddressNote : undefined}
              >
                {pairing.code.pair_links.length > 1 ? (
                  // A pop-up button, not segments: addresses are long and there can be several,
                  // which no row can hold side by side at the minimum window width.
                  <Select
                    aria-label={t.pairOtherAddress}
                    value={String(linkIndex)}
                    onChange={(e) => setLinkIndex(Number(e.target.value))}
                  >
                    {pairing.code.pair_links.map((l, i) => (
                      <option key={l.url} value={i}>
                        {l.address}
                      </option>
                    ))}
                  </Select>
                ) : (
                  <span className="lt-value">{link.address}</span>
                )}
              </Row>
            )}
            {pairing.expired ? (
              <Row label={t.pairExpired}>
                <PushButton onClick={() => cancelPairing.run()}>{t.cancel}</PushButton>
                <PushButton
                  variant="primary"
                  disabled={newCode.pending}
                  onClick={() => newCode.run()}
                >
                  {t.pairNewCode}
                </PushButton>
              </Row>
            ) : (
              <Row
                leading={<Loader2 className="lt-spin lt-secondary h-4 w-4 shrink-0" aria-hidden />}
                label={fmt(t.pairWaiting, { name: pairing.name })}
                description={`${t.tokenNotice} ${fmt(t.pairExpiresAt, {
                  time: time(pairing.code.expires_at),
                })}`}
              >
                <ConfirmButton
                  label={t.pairCancel}
                  cancelLabel={t.pairKeep}
                  confirmLabel={t.pairCancelConfirm}
                  onConfirm={async () => {
                    await cancelPairing.run();
                  }}
                />
              </Row>
            )}
          </Group>
        </Section>
      )}
    </>
  );
}

function PairValue({
  t,
  label,
  description,
  value,
}: {
  t: Dictionary;
  label: string;
  /** A hint goes under the label, where it can wrap, instead of lengthening the label. */
  description?: string;
  value: string;
}) {
  return (
    <Row label={label} description={description} indent>
      <span className="lt-value">{value}</span>
      <CopyButton t={t} value={value} label={fmt(t.copyNamed, { name: label })} />
    </Row>
  );
}

