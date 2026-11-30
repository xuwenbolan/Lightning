import { useEffect, useRef, useState } from "react";
import { Check, Loader2 } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { Countdown } from "@/components/ui/Countdown";
import { PushButton, Segmented } from "@/components/ui/primitives";
import { Sheet } from "@/components/ui/Sheet";
import { announce } from "@/lib/announce";
import { useAction, useCopy, useTauriEvent } from "@/lib/hooks";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { api, type BridgeStatus, type Invite, type PairedPeer } from "@/lib/tauri";
import { isMod } from "@/lib/utils";
import type { CoreData } from "@/state/core-data";
import { svgDataUrl } from "@/lib/qr";
import { closeIosSetup, IosSetupGuide } from "../devices/IosSetupGuide";
import { PhonePairing } from "../devices/PhonePairing";
import { useDelayed } from "./useDelayed";
import type { PeopleSheet, PeopleView } from "./view";

/**
 * This device's invite, for a person or for another computer of the user's, as a QR code and
 * a code to paste. One use, ten minutes; closing the sheet withdraws it. "Add Device" also
 * pairs a phone (the Phone segment hosts the phone pairing flow as it is), and from there
 * opens the iPhone setup guide, which then fills the sheet until it is closed.
 */
export function InviteSheet({
  t,
  locale,
  sheet,
  view,
  onViewChange,
  bridge,
  data,
  onClose,
  onAdded,
  onOpenBridgeSettings,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  sheet: Extract<PeopleSheet, { kind: "invite" }>;
  view: PeopleView;
  onViewChange: (patch: Partial<PeopleView>) => void;
  bridge: BridgeStatus | null;
  data: Pick<CoreData, "deviceChanged">;
  onClose: () => void;
  /** Someone was added (by this invite or a phone): select them. */
  onAdded: (peer: PairedPeer) => void;
  onOpenBridgeSettings: () => void;
}) {
  const device = sheet.invite === "device";
  const phone = device && sheet.segment === "phone";
  const ios = phone ? view.ios : null;
  const [invite, setInvite] = useState<Invite | null>(null);
  const [expired, setExpired] = useState(false);
  const [added, setAdded] = useState<PairedPeer | null>(null);
  const copyRef = useRef<HTMLButtonElement>(null);
  const doneRef = useRef<HTMLButtonElement>(null);
  const latestInvite = useRef<Invite | null>(null);
  latestInvite.current = invite;
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const create = useAction(async () => {
    const old = latestInvite.current;
    // One invite on screen at a time; the one it replaces stops working.
    if (old) void api.cancelInvite(old.id).catch(() => {});
    setInvite(null);
    setExpired(false);
    const made = await api.createInvite(sheet.invite);
    // The sheet went while it was being made: nobody can see it, so it must not stay valid.
    if (!mounted.current) {
      void api.cancelInvite(made.id).catch(() => {});
      return;
    }
    setInvite(made);
  });
  const slow = useDelayed(create.pending, 300);

  // A computer invite is made when the sheet (or its Computer segment) is first shown.
  const asked = useRef(false);
  useEffect(() => {
    if (phone || asked.current) return;
    asked.current = true;
    void create.run();
  }, [phone, create]);

  // Withdrawn when the sheet goes, unless it was used.
  const used = useRef(false);
  useEffect(
    () => () => {
      const open = latestInvite.current;
      if (open && !used.current) void api.cancelInvite(open.id).catch(() => {});
    },
    [],
  );

  useTauriEvent(api.onCoreEvent, (ev) => {
    if (ev.event !== "invite_accepted" || ev.invite_id !== latestInvite.current?.id) return;
    used.current = true;
    const { peer } = ev;
    if (peer.kind === "device") {
      const { kind: _kind, ...row } = peer;
      data.deviceChanged(row);
    }
    setAdded(peer);
    announce(addedText(t, peer));
  });
  useEffect(() => {
    if (added) doneRef.current?.focus();
  }, [added]);
  // Copy Code takes focus once the code is there.
  useEffect(() => {
    if (invite && !added) copyRef.current?.focus();
  }, [invite, added]);

  const { state: copyState, copy } = useCopy({ copied: t.copied, failed: t.copyFailed });
  const finish = () => {
    if (added) onAdded(added);
    onClose();
  };

  const title = device ? t.inviteDeviceTitle : t.invitePersonTitle;
  const description = phone ? undefined : device ? t.inviteDeviceDesc : t.invitePersonDesc;

  // The iPhone guide in the sheet: Close Guide goes back to the Phone segment; once the
  // Shortcuts' iPhone exists, Done closes the sheet and shows it.
  if (ios) {
    const made = ios.credentials?.device;
    const leaveGuide = () => {
      void closeIosSetup(ios);
      if (made) {
        onAdded({ kind: "device", ...made });
        onClose();
      } else {
        onViewChange({ ios: null });
      }
    };
    return (
      <Sheet
        closeLabel={t.close}
        closeButton={false}
        open
        width="lg"
        onClose={() => {
          if (made) onAdded({ kind: "device", ...made });
          onClose();
        }}
        title={t.iosSetupEntry}
        description={t.iosSetupSub}
        footer={
          <PushButton variant={made ? "primary" : "default"} onClick={leaveGuide}>
            {made ? t.pairDone : t.iosSetupClose}
          </PushButton>
        }
      >
        <IosSetupGuide
          t={t}
          locale={locale}
          ios={ios}
          data={data}
          onChange={(patch) => onViewChange({ ios: { ...ios, ...patch } })}
        />
      </Sheet>
    );
  }

  return (
    <Sheet
      closeLabel={t.close}
      closeButton={false}
      open
      onClose={finish}
      title={title}
      description={description}
      initialFocus={phone ? undefined : copyRef}
      footer={
        <PushButton ref={doneRef} variant={added ? "primary" : "default"} onClick={finish}>
          {t.pairDone}
        </PushButton>
      }
    >
      {device && (
        <div className="lt-sheet-seg">
          <Segmented
            label={t.inviteDeviceKind}
            value={sheet.segment}
            options={[
              { value: "computer", label: t.inviteComputer },
              { value: "phone", label: t.invitePhone },
            ]}
            onChange={(segment) => onViewChange({ sheet: { ...sheet, segment } })}
          />
        </div>
      )}

      {phone ? (
        <PhonePairing
          t={t}
          locale={locale}
          view={view}
          onViewChange={onViewChange}
          bridge={bridge}
          data={data}
          onAdded={(row) => {
            onAdded({ kind: "device", ...row });
            onClose();
          }}
          onOpenBridgeSettings={onOpenBridgeSettings}
        />
      ) : (
        <div
          className="lt-invite"
          onKeyDown={(e) => {
            // ⌘C with nothing selected copies the code, as the menu command would.
            if (!invite || expired || !isMod(e) || e.key.toLowerCase() !== "c") return;
            if (window.getSelection()?.toString()) return;
            e.preventDefault();
            void copy(invite.uri);
          }}
        >
          <div
            className="lt-invite-qr"
            data-expired={expired || undefined}
            data-added={!!added || undefined}
          >
            {added ? (
              <div className="lt-invite-done">
                <Check strokeWidth={2.5} aria-hidden />
              </div>
            ) : invite ? (
              <>
                {/* An image, not inline markup: no HTML sink, and the CSP allows data: images. */}
                <img className="lt-qr" src={svgDataUrl(invite.qr_svg)} alt={t.inviteQrAlt} />
                {expired && <span className="lt-invite-expired">{t.inviteExpired}</span>}
              </>
            ) : (
              <div className="lt-invite-wait" role="status">
                {slow && (
                  <>
                    <Loader2 className="lt-spin" aria-hidden />
                    <span>{t.inviteCreating}</span>
                  </>
                )}
              </div>
            )}
          </div>

          {added ? (
            <p className="lt-invite-result" role="status">
              {addedText(t, added)}
            </p>
          ) : create.problem ? (
            <div className="lt-invite-line">
              <ErrorText t={t} problem={create.problem} />
              <PushButton onClick={() => create.run()}>{t.tryAgain}</PushButton>
            </div>
          ) : (
            invite && (
              <>
                <div className="lt-invite-line">
                  <span
                    className="lt-mono lt-selectable lt-truncate lt-invite-code"
                    data-expired={expired || undefined}
                    title={invite.uri}
                  >
                    {invite.uri}
                  </span>
                  {expired ? (
                    <PushButton ref={copyRef} variant="primary" onClick={() => create.run()}>
                      {t.inviteNew}
                    </PushButton>
                  ) : (
                    <PushButton ref={copyRef} onClick={() => void copy(invite.uri)}>
                      {copyState === "copied" ? t.copied : t.inviteCopyCode}
                    </PushButton>
                  )}
                </div>
                {!expired && (
                  <p className="lt-invite-expiry">
                    <Countdown
                      until={invite.expires_at}
                      render={(time) => fmt(t.inviteExpiresIn, { time })}
                      minuteLeft={t.inviteMinuteLeft}
                      onExpire={() => setExpired(true)}
                    />
                  </p>
                )}
              </>
            )
          )}

          {!added && (
            <>
              <p className="lt-invite-consent">
                {device ? t.inviteDeviceConsent : t.invitePersonConsent}
              </p>
              <p className="lt-note">{t.inviteOtherSide}</p>
            </>
          )}
        </div>
      )}
    </Sheet>
  );
}

function addedText(t: Dictionary, peer: PairedPeer): string {
  return fmt(peer.kind === "device" ? t.inviteAddedDevice : t.inviteAddedToPeople, {
    name: peer.name,
  });
}
