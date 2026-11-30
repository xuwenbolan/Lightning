import { useEffect, useId, useRef, useState } from "react";
import { ErrorText } from "@/components/ErrorText";
import { Fingerprint } from "@/components/ui/Fingerprint";
import { PushButton } from "@/components/ui/primitives";
import { Sheet } from "@/components/ui/Sheet";
import { fmt, plural, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { fileIcon, platformLabel } from "@/lib/present";
import { expiryText, truncateMiddle } from "@/lib/summary";
import type { Contact, IncomingOffer, TrustedDevice } from "@/lib/tauri";
import { formatBytes } from "@/lib/utils";
import type { RequestCenter } from "@/state/requests";
import { alwaysAcceptFor, sheetChoice, type SheetChoice } from "@/state/requests-model";
import { SenderMark } from "./RequestBar";

/** File names listed before "and N more". */
const LISTED = 8;

/**
 * Everything about one request before saying yes (design-w2 3.2): who it really is (the name
 * from this user's own record, the Device ID), what it holds, where it goes, and whether to
 * take files from them without asking from now on. Esc closes it without ignoring anything.
 */
export function RequestDetailsSheet({
  open,
  t,
  locale,
  offer,
  device,
  contact,
  instant,
  downloadDir,
  autoAcceptMaxBytes,
  center,
  onClose,
  onChangeFolder,
}: {
  /** False while it plays its exit; the request stays on it meanwhile. */
  open: boolean;
  t: Dictionary;
  locale: SupportedLocale;
  offer: IncomingOffer;
  device?: TrustedDevice;
  contact?: Contact;
  instant: boolean;
  downloadDir: string;
  autoAcceptMaxBytes: number;
  center: RequestCenter;
  onClose: () => void;
  /** To Settings › Receiving: accepting takes no folder of its own. */
  onChangeFolder: () => void;
}) {
  const name = offer.shown_name;
  const person = offer.peer_kind === "person";
  const already = device ? device.auto_accept_files : !!contact?.auto_accept;
  // The sheet stays mounted from one request to the next (it plays its exit with the last
  // one): what was ticked or armed belongs to the request it was done on.
  const [choice, setChoice] = useState<SheetChoice | null>(null);
  const { always, blockArmed } = sheetChoice(choice, offer.id, already);
  const choose = (patch: Omit<SheetChoice, "offerId">) =>
    setChoice((last) => ({ ...(last?.offerId === offer.id ? last : {}), offerId: offer.id, ...patch }));
  const setAlways = (value: boolean) => choose({ always: value });
  const setBlockArmed = (value: boolean) => choose({ blockArmed: value });
  const accept = useRef<HTMLButtonElement>(null);
  const checkId = useId();
  const noteId = useId();
  const busy = center.busy[offer.id];
  const problem = center.problems[offer.id];
  const pending = offer.state === "pending" || offer.state === "ignored";

  // The request was dealt with elsewhere (accepted in the bar, withdrawn, expired): close.
  useEffect(() => {
    if (open && !pending) onClose();
  }, [open, pending, onClose]);

  const names = (offer.summary.top_names ?? []).slice(0, LISTED);
  const more = offer.summary.file_count - names.length;
  const platform = device?.platform ?? contact?.platform;
  const membership =
    offer.peer_kind === "device"
      ? t.reqYourDevice
      : offer.not_in_people
        ? t.reqNotInPeople
        : t.reqInPeople;
  const limit = formatBytes(autoAcceptMaxBytes);

  async function onAccept() {
    if (busy) return;
    const alwaysAccept = alwaysAcceptFor(offer, device, contact, always);
    if (await center.accept(offer, { alwaysAccept })) onClose();
  }

  const conflict = offer.name_conflict && (
    <p className="lt-danger-text lt-small">{fmt(t.reqNameConflict, { name })}</p>
  );

  return (
    <Sheet
      open={open}
      onClose={onClose}
      instant={instant}
      closeLabel={t.close}
      // A name conflict starts on ✕: accepting is a deliberate step then.
      initialFocus={offer.name_conflict ? undefined : accept}
      title={
        <span className="lt-sheet-person">
          <SenderMark offer={offer} device={device} size={48} />
          <span className="lt-sheet-person-text">
            <span className="lt-truncate" title={name}>
              {name}
            </span>
            <span className="lt-sheet-person-meta">
              {[platform ? platformLabel(t, platform) : null, membership].filter(Boolean).join(" · ")}
            </span>
          </span>
        </span>
      }
      description={
        <span className="lt-sheet-id">
          {t.deviceIdShort}{" "}
          <Fingerprint nodeId={offer.node_id} copy />
        </span>
      }
      footer={
        <>
          {person && (
            <span className="lt-sheet-foot-lead">
              {blockArmed ? (
                <span className="lt-confirm">
                  <span>{fmt(t.reqBlockConfirm, { name })}</span>
                  <PushButton
                    className="lt-btn-danger"
                    aria-disabled={busy ? true : undefined}
                    onClick={async () => {
                      if (!busy && (await center.block(offer))) onClose();
                    }}
                  >
                    {t.reqBlockButton}
                  </PushButton>
                </span>
              ) : (
                <button type="button" className="lt-link lt-link-danger" onClick={() => setBlockArmed(true)}>
                  {fmt(t.reqBlock, { name })}
                </button>
              )}
            </span>
          )}
          {offer.state === "pending" && (
            <PushButton
              aria-disabled={busy ? true : undefined}
              onClick={async () => {
                if (!busy && (await center.ignore(offer))) onClose();
              }}
            >
              {t.requestIgnore}
            </PushButton>
          )}
          <PushButton
            ref={accept}
            variant={offer.name_conflict ? "default" : "primary"}
            aria-disabled={busy ? true : undefined}
            onClick={() => void onAccept()}
          >
            {t.requestAccept}
          </PushButton>
        </>
      }
    >
      <div className="lt-sheet-summary">
        <span>
          {plural(locale, t.reqSheetSummary, offer.summary.file_count, {
            size: formatBytes(offer.summary.total_bytes),
          })}
        </span>
        <span className="lt-secondary">{expiryText(t, locale, offer.expires_at)}</span>
      </div>
      {offer.summary.file_count === 0 && names.length === 0 ? (
        <p className="lt-secondary lt-small">{t.reqNoFileList}</p>
      ) : (
        <ul className="lt-sheet-files" aria-label={t.selectedFiles}>
          {names.map((file, i) => {
            const Icon = fileIcon(file, offer.summary.is_dir && names.length === 1);
            return (
              <li key={`${i}:${file}`} title={file}>
                <Icon className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.5} aria-hidden />
                <span className="lt-truncate">{truncateMiddle(file)}</span>
              </li>
            );
          })}
          {more > 0 && names.length > 0 && (
            <li className="lt-secondary">{fmt(t.reqMoreFiles, { n: more })}</li>
          )}
        </ul>
      )}
      <div className="lt-sheet-row">
        <span className="lt-secondary">{t.reqSavesTo}</span>
        <span className="lt-mono lt-truncate" title={downloadDir}>
          {truncateMiddle(downloadDir, 48)}
        </span>
        <button type="button" className="lt-link" onClick={onChangeFolder}>
          {t.reqChangeFolder}
        </button>
      </div>
      {offer.not_in_people ? (
        <p className="lt-secondary lt-small">{fmt(t.reqPromoteNote, { name })}</p>
      ) : (
        <div className="lt-sheet-check">
          <input
            id={checkId}
            type="checkbox"
            className="lt-checkbox"
            checked={always}
            disabled={already}
            aria-describedby={noteId}
            onChange={(e) => setAlways(e.currentTarget.checked)}
          />
          <label htmlFor={checkId}>{fmt(t.reqAlwaysAccept, { name })}</label>
          <span id={noteId} className="lt-secondary lt-small">
            {fmt(t.reqAlwaysNote, { limit })}
          </span>
        </div>
      )}
      {conflict}
      {problem && <ErrorText t={t} problem={problem} />}
    </Sheet>
  );
}
