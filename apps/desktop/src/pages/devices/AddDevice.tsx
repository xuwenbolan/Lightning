import { useId, useState } from "react";
import { Loader2, Plus, Smartphone } from "lucide-react";
import { CopyButton } from "@/components/CopyButton";
import { ErrorText } from "@/components/ErrorText";
import {
  ConfirmButton,
  Field,
  Group,
  IconTile,
  PushButton,
  Row,
  Section,
  Segmented,
  Select,
  StatusText,
} from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { localProblem, toErrorCode, type Problem } from "@/lib/errors";
import { useAction, useExpired } from "@/lib/hooks";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { extractPairingCode, extractShareLink } from "@/lib/links";
import { api, type BridgeStatus, type InviteDetails, type TrustedDevice } from "@/lib/tauri";
import { svgDataUrl } from "@/lib/qr";
import { isImeEnter } from "@/lib/utils";
import { cleanDeviceName, DEVICE_NAME_MAX } from "@/lib/validate";
import type { CoreData } from "@/state/core-data";
import type { DevicesView } from "../DevicesPage";
import { IosSetupGuide } from "./IosSetupGuide";

/**
 * Adding a device: another computer with a one-time invite (made on one side, pasted on the
 * other), or a phone with a one-time pairing code shown as a QR. Neither creates a device
 * until the other side has used it. The invite and the code live above this panel (in
 * `DevicesView`), so leaving the page does not lose them, and `MainWindow` hears how they end.
 */
export function AddDevice({
  t,
  locale,
  view,
  onViewChange,
  bridge,
  data,
  onAdded,
  onOpenShareLink,
  onOpenBridgeSettings,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  view: DevicesView;
  onViewChange: (patch: Partial<DevicesView>) => void;
  /** What the LAN bridge is doing; null while not known yet. */
  bridge: BridgeStatus | null;
  data: Pick<CoreData, "deviceChanged">;
  /** A device was added: show it. */
  onAdded: (device: TrustedDevice) => void;
  onOpenShareLink: (link: string) => void;
  onOpenBridgeSettings: () => void;
}) {
  const [phoneKind, setPhoneKind] = useState<"ios" | "android">("android");
  const [phoneName, setPhoneName] = useState("");
  const [linkIndex, setLinkIndex] = useState(0);
  const [codeProblem, setCodeProblem] = useState<Problem | null>(null);
  const [addedPerson, setAddedPerson] = useState<string | null>(null);
  // A pasted invite waiting for the user's yes. The inviter chose whether it adds a device or
  // a person, so nothing is accepted before the user has seen which.
  const [confirming, setConfirming] = useState<{ uri: string; details: InviteDetails } | null>(
    null,
  );
  const code = view.pendingCode;
  const { invite, pairing, shortcut, ios } = view;
  const inviteExpired = useExpired(invite?.expires_at);
  const time = (iso: string) =>
    new Date(iso).toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" });

  // A share link in the invite field: the other kind of `lightning://` text.
  const shareLink = extractPairingCode(code) ? null : extractShareLink(code);

  const createInvite = useAction(async () => {
    // One invite on screen at a time; the one it replaces stops working.
    if (invite) void api.cancelInvite(invite.id).catch(() => {});
    onViewChange({ invite: await api.createInvite("device") });
  });

  // Step one: read the invite and show what accepting it would do.
  const inspectInvite = useAction(async () => {
    const found = extractPairingCode(code);
    if (!found) {
      // Not worth a round trip, and the core's message for it talks about share links.
      setCodeProblem(localProblem("invalid_invite"));
      return;
    }
    setCodeProblem(null);
    setAddedPerson(null);
    setConfirming(null);
    // An old device code is sent too: the core explains that it is no longer accepted.
    const details = await api.inspectInvite(found);
    if (details.expired) {
      setCodeProblem(localProblem("invite_expired"));
      return;
    }
    setConfirming({ uri: found, details });
  });

  // Step two, only from the confirmation: use the invite.
  const acceptInvite = useAction(async () => {
    if (!confirming) return;
    const peer = await api.acceptInvite(confirming.uri);
    setConfirming(null);
    onViewChange({ pendingCode: "" });
    if (peer.kind === "device") {
      const { kind: _kind, ...device } = peer;
      data.deviceChanged(device);
      announce(fmt(t.inviteUsed, { name: device.name }));
      onAdded(device);
    } else {
      // An invite from someone's "Add Person": they are in People now, not a device.
      setAddedPerson(peer.name);
    }
  });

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
    if (pairing && !pairing.expired) void api.cancelPhonePairing(pairing.code.pairing_id).catch(() => {});
    setPhoneName("");
    onViewChange({
      ios: { setup, name: typedName ?? "", credentials: null, connected: false },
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
  const inviteProblem =
    codeProblem ?? inspectInvite.problem ?? acceptInvite.problem ?? createInvite.problem;
  const phoneProblem =
    pairPhone.problem ??
    startIosSetup.problem ??
    createShortcut.problem ??
    restartBridge.problem ??
    (bridgeFailed && { code: toErrorCode(bridgeFailed.code), detail: bridgeFailed.message });
  const pairingProblem = newCode.problem ?? cancelPairing.problem;

  if (ios) {
    return (
      <IosSetupGuide
        t={t}
        locale={locale}
        ios={ios}
        data={data}
        onChange={(patch) => onViewChange({ ios: { ...ios, ...patch } })}
        onClose={(added) => {
          onViewChange({ ios: null });
          if (added) onAdded(added);
        }}
      />
    );
  }

  return (
    <>
      <div className="lt-detail-head">
        <IconTile icon={Plus} size="lg" />
        <div className="min-w-0">
          <h3 className="lt-detail-title">{t.addDevice}</h3>
          <div className="lt-list-item-sub">{t.addDeviceSub}</div>
        </div>
      </div>

      <Section
        title={t.addComputerTitle}
        note={
          inviteProblem ? (
            <ErrorText t={t} problem={inviteProblem} />
          ) : addedPerson ? (
            <StatusText tone="ok">{fmt(t.inviteAddedPerson, { name: addedPerson })}</StatusText>
          ) : shareLink ? (
            <StatusText>
              {t.codeIsShareLink}{" "}
              <button
                type="button"
                className="lt-link lt-link-inline"
                onClick={() => onOpenShareLink(shareLink)}
              >
                {t.codeReceiveAction}
              </button>
            </StatusText>
          ) : (
            t.addComputerNote
          )
        }
      >
        <Group>
          <Row
            label={t.myCodeLabel}
            description={
              invite &&
              (inviteExpired
                ? t.inviteExpiredNote
                : fmt(t.inviteValidUntil, { time: time(invite.expires_at) }))
            }
          >
            {invite && !inviteExpired && (
              <>
                <span className="lt-value">{invite.uri}</span>
                <CopyButton t={t} value={invite.uri} />
              </>
            )}
            <PushButton disabled={createInvite.pending} onClick={() => createInvite.run()}>
              {invite ? t.inviteRenew : t.inviteCreate}
            </PushButton>
          </Row>
          <Row label={t.theirCodeLabel}>
            <Field
              width="lg"
              aria-label={t.theirCodeLabel}
              placeholder={t.theirCodePlaceholder}
              value={code}
              onChange={(e) => {
                // An invite pasted with the message around it is the invite.
                onViewChange({
                  pendingCode: extractPairingCode(e.target.value) ?? e.target.value,
                });
                setCodeProblem(null);
                setAddedPerson(null);
                setConfirming(null);
                inspectInvite.clearProblem();
                acceptInvite.clearProblem();
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !isImeEnter(e) && !confirming) void inspectInvite.run();
              }}
            />
            <PushButton
              variant="primary"
              disabled={!code.trim() || inspectInvite.pending || !!confirming}
              onClick={() => inspectInvite.run()}
            >
              {inspectInvite.pending ? t.adding : t.addBtn}
            </PushButton>
          </Row>
        </Group>
        {confirming && (
          <InviteConfirmation
            t={t}
            details={confirming.details}
            time={time}
            pending={acceptInvite.pending}
            onCancel={() => {
              setConfirming(null);
              acceptInvite.clearProblem();
            }}
            onAccept={() => acceptInvite.run()}
          />
        )}
      </Section>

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
              <Row label={t.pairOtherAddress}>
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

/**
 * The sheet between pasting an invite and using it: who made it, what accepting does, and
 * until when it works. A device invite makes the inviter trusted (files without asking, the
 * clipboard on the same network), so for it focus and Return go to Cancel, never to Accept.
 * Esc cancels.
 */
function InviteConfirmation({
  t,
  details,
  time,
  pending,
  onCancel,
  onAccept,
}: {
  t: Dictionary;
  details: InviteDetails;
  time: (iso: string) => string;
  pending: boolean;
  onCancel: () => void;
  onAccept: () => void;
}) {
  const device = details.kind === "device";
  const name = details.name?.trim() || t.inviteUnnamed;
  const titleId = useId();
  return (
    <div
      role="alertdialog"
      aria-labelledby={titleId}
      className="lt-group lt-invite-confirm"
      onKeyDown={(e) => {
        if (e.key !== "Escape" || pending) return;
        e.stopPropagation();
        onCancel();
      }}
    >
      <Row
        label={
          <span id={titleId}>
            {fmt(device ? t.inviteConfirmDeviceTitle : t.inviteConfirmPersonTitle, { name })}
          </span>
        }
        description={
          <>
            {device ? t.inviteConfirmDeviceNote : t.inviteConfirmPersonNote}{" "}
            {details.known_as && fmt(t.inviteConfirmKnown, { name: details.known_as.name })}{" "}
            {fmt(t.inviteConfirmExpires, { time: time(details.expires_at) })}
          </>
        }
      >
        <PushButton autoFocus={device} disabled={pending} onClick={onCancel}>
          {t.cancel}
        </PushButton>
        <PushButton
          variant={device ? "default" : "primary"}
          autoFocus={!device}
          disabled={pending}
          onClick={onAccept}
        >
          {pending ? t.adding : device ? t.inviteAcceptDevice : t.inviteAcceptPerson}
        </PushButton>
      </Row>
    </div>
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
