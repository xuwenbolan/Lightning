import { useEffect, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { Field, PushButton, StatusText } from "@/components/ui/primitives";
import { Sheet } from "@/components/ui/Sheet";
import { announce } from "@/lib/announce";
import { localProblem, toProblem, type Problem } from "@/lib/errors";
import { fmt, type Dictionary } from "@/lib/i18n";
import { extractPairingCode, extractShareLink } from "@/lib/links";
import { api, type InviteDetails, type PairedPeer } from "@/lib/tauri";
import { isImeEnter } from "@/lib/utils";
import { InviteConfirm, inviteName } from "./InviteConfirm";

/**
 * Someone else's invite: paste it (step 1), see who made it and what adding them does (step 2),
 * then add. Opened by Enter Invite Code… or by pasting an invite anywhere, which goes straight
 * to step 2. Nothing is stored before the user's yes.
 */
export function EnterInviteSheet({
  t,
  code,
  onClose,
  onAccepted,
  onShow,
  onOpenShareLink,
}: {
  t: Dictionary;
  /** Text pasted somewhere else: read at once. */
  code: string;
  onClose: () => void;
  /** Added: the sheet closes and the new row is selected. */
  onAccepted: (peer: PairedPeer) => void;
  /** Already known: show them instead. */
  onShow: (peer: PairedPeer) => void;
  onOpenShareLink: (link: string) => void;
}) {
  const [text, setText] = useState(code);
  const [step, setStep] = useState<"enter" | "confirm">("enter");
  const [found, setFound] = useState<{ uri: string; details: InviteDetails } | null>(null);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [notACode, setNotACode] = useState(false);
  const [busy, setBusy] = useState<"inspect" | "accept" | null>(null);
  const fieldRef = useRef<HTMLInputElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const addRef = useRef<HTMLButtonElement>(null);

  const invite = extractPairingCode(text);
  const shareLink = invite ? null : extractShareLink(text);

  async function inspect(source = text) {
    const uri = extractPairingCode(source);
    if (!uri) {
      setNotACode(true);
      return;
    }
    setNotACode(false);
    setProblem(null);
    setBusy("inspect");
    try {
      // An old device code goes too: the core explains that it is no longer accepted.
      const details = await api.inspectInvite(uri);
      setFound({ uri, details });
      setStep("confirm");
    } catch (error) {
      setProblem(toProblem(error));
    } finally {
      setBusy(null);
    }
  }

  // A pasted invite: straight to who made it.
  const first = useRef(true);
  useEffect(() => {
    if (!first.current) return;
    first.current = false;
    if (code && extractPairingCode(code)) void inspect(code);
    // Runs once, for the code the sheet was opened with.
  }, []);

  async function accept() {
    if (!found || busy) return;
    setProblem(null);
    setBusy("accept");
    try {
      const peer = await api.acceptInvite(found.uri);
      announce(fmt(t.inviteAddedShort, { name: peer.name }));
      onAccepted(peer);
    } catch (error) {
      setProblem(toProblem(error));
      setBusy(null);
    }
  }

  const details = found?.details;
  const device = details?.kind === "device";
  const known = details?.known_as ?? null;
  // A person invite from someone already here (as a person or one of the user's devices):
  // show them, there is nothing to add. A device invite is accepted again even then: the
  // other computer may have removed this one and be pairing anew.
  const alreadyThere = !!known && details?.kind === "person";
  const expired = !!details?.expired;
  const name = details ? inviteName(details) : null;

  // Focus: the field in step 1; in step 2 the default button, except for a device invite,
  // where trust is given away: there focus (and ↩) go to Cancel.
  const initialFocus = step === "enter" ? fieldRef : device ? cancelRef : addRef;
  useEffect(() => {
    if (step !== "confirm") return;
    (device || expired || !found ? cancelRef : addRef).current?.focus();
  }, [step, device, expired, found]);

  const title =
    step === "enter" || !details
      ? t.enterInviteTitle
      : alreadyThere
        ? t.enterInviteKnownTitle
        : name
          ? fmt(device ? t.enterInviteDeviceTitle : t.enterInvitePersonTitle, { name })
          : device
            ? t.enterInviteDeviceTitleUnnamed
            : t.enterInvitePersonTitleUnnamed;

  return (
    <Sheet
      closeLabel={t.close}
      closeButton={false}
      open
      onClose={() => {
        if (busy !== "accept") onClose();
      }}
      title={title}
      width="md"
      initialFocus={initialFocus}
      dismissable={busy !== "accept"}
      footer={
        step === "enter" ? (
          <>
            <PushButton onClick={onClose}>{t.cancel}</PushButton>
            <PushButton
              variant="primary"
              disabled={!invite || busy !== null}
              onClick={() => void inspect()}
            >
              {busy === "inspect" ? t.adding : t.enterInviteContinue}
            </PushButton>
          </>
        ) : (
          <>
            <PushButton ref={cancelRef} disabled={busy === "accept"} onClick={onClose}>
              {expired ? t.close : t.cancel}
            </PushButton>
            {details && !expired && alreadyThere && known && (
              <PushButton ref={addRef} variant="primary" onClick={() => onShow(known)}>
                {t.enterInviteShow}
              </PushButton>
            )}
            {details && !expired && !alreadyThere && (
              <PushButton
                ref={addRef}
                variant={device ? "default" : "primary"}
                disabled={busy === "accept"}
                onClick={() => void accept()}
              >
                {busy === "accept" ? (
                  <>
                    <Loader2 className="lt-spin h-3.5 w-3.5" aria-hidden />
                    {t.adding}
                  </>
                ) : name ? (
                  fmt(t.enterInviteAddNamed, { name })
                ) : (
                  t.addBtn
                )}
              </PushButton>
            )}
          </>
        )
      }
    >
      {step === "enter" ? (
        <div className="lt-invite-enter">
          <Field
            ref={fieldRef}
            width="xl"
            aria-label={t.enterInvitePlaceholder}
            aria-invalid={notACode || undefined}
            placeholder={t.enterInvitePlaceholder}
            value={text}
            onChange={(e) => {
              setText(e.target.value);
              setNotACode(false);
              setProblem(null);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !isImeEnter(e)) {
                e.preventDefault();
                void inspect();
              }
            }}
          />
          {notACode && !shareLink && <StatusText tone="danger">{t.enterInviteNotACode}</StatusText>}
          {shareLink && (
            <StatusText>
              {t.codeIsShareLink}{" "}
              <button
                type="button"
                className="lt-link lt-link-inline"
                onClick={() => {
                  onClose();
                  onOpenShareLink(shareLink);
                }}
              >
                {t.codeReceiveAction}
              </button>
            </StatusText>
          )}
          {problem && <ErrorText t={t} problem={problem} />}
        </div>
      ) : (
        details && (
          <>
            <InviteConfirm t={t} details={details} alreadyThere={alreadyThere} />
            {expired && <ErrorText t={t} problem={localProblem("invite_expired")} />}
            {problem && <ErrorText t={t} problem={problem} />}
          </>
        )
      )}
    </Sheet>
  );
}
