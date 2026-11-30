import { useEffect, useRef, useState } from "react";
import { ErrorText } from "@/components/ErrorText";
import { Avatar } from "@/components/ui/Avatar";
import { Fingerprint } from "@/components/ui/Fingerprint";
import {
  ConfirmButton,
  Field,
  Group,
  PushButton,
  Row,
  Section,
  StatusDot,
  StatusText,
  Toggle,
} from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { toProblem, type Problem } from "@/lib/errors";
import { useAction } from "@/lib/hooks";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import type { StatusLine } from "@/lib/people";
import { platformLabel, relativeTime } from "@/lib/present";
import {
  api,
  type Contact,
  type ContactPresence,
  type OutgoingOffer,
  type TransferProgressEvent,
} from "@/lib/tauri";
import { formatBytes, isImeEnter } from "@/lib/utils";
import { PeerSends } from "./PeerSends";
import { SendZone } from "./SendZone";

/** Longest name the core keeps (`PeerInfo` is cut at 64 characters). */
const NAME_MAX = 64;

export interface PersonDetailProps {
  t: Dictionary;
  locale: SupportedLocale;
  contact: Contact;
  status: StatusLine;
  presence: ContactPresence | undefined;
  sends: OutgoingOffer[];
  transfers: TransferProgressEvent[];
  dropHover: boolean;
  /** The user hides their own presence, so nobody's presence is measured either. */
  presenceHidden: boolean;
  onChanged: (contact: Contact) => void;
  /** They are gone from the list: select the neighbour row. */
  onRemoved: () => void;
  onPick: (folder: boolean) => void;
  onOpenPrivacy: () => void;
}

/** Name, status line and platform at the top of a person's detail. */
export function PersonHead({
  t,
  contact,
  status,
  title,
}: {
  t: Dictionary;
  contact: Contact;
  status: StatusLine;
  /** Replaces the name (the rename field). */
  title?: React.ReactNode;
}) {
  return (
    <div className="lt-detail-head">
      <Avatar name={contact.name} size={48} suggested={contact.state === "suggested"} />
      <div className="lt-people-head-main">
        {title ?? (
          <h3
            className="lt-detail-title lt-truncate"
            data-blocked={contact.state === "blocked" || undefined}
            title={contact.name}
          >
            {contact.name}
          </h3>
        )}
        <div className="lt-list-item-sub">
          {status.tone !== "none" && <StatusDot tone={status.tone} />}
          <span className="lt-truncate" data-emphasis={status.emphasis}>
            {status.text}
            {contact.platform !== "unknown" && ` · ${platformLabel(t, contact.platform)}`}
          </span>
        </div>
        {contact.asserted_name && contact.asserted_name !== contact.name && (
          <div className="lt-people-asserted lt-truncate" title={contact.asserted_name}>
            {fmt(t.peopleCallsThemselves, { name: contact.asserted_name })}
          </div>
        )}
      </div>
    </div>
  );
}

/** "By invite · 3 Nov 2026" and "2 days ago" / "None yet", for the Details group. */
export function PersonFacts({
  t,
  locale,
  contact,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  contact: Contact;
}) {
  const origin =
    contact.origin === "invite"
      ? t.peopleOriginInvite
      : contact.origin === "received_from"
        ? t.peopleOriginReceived
        : t.peopleOriginSent;
  const date = new Date(contact.created_at).toLocaleDateString(locale, {
    year: "numeric",
    month: "short",
    day: "numeric",
  });
  return (
    <>
      {/* The same two facts, by the same names, as a device's details. */}
      <Row label={t.deviceAddedLabel}>
        <span className="lt-secondary">{date}</span>
      </Row>
      <Row label={t.peopleAddedLabel}>
        <span className="lt-secondary lt-truncate">{origin}</span>
      </Row>
      <Row label={t.peopleLastTransfer}>
        <span className="lt-secondary">
          {contact.last_transfer_at
            ? relativeTime(locale, contact.last_transfer_at)
            : t.peopleNoneYet}
        </span>
      </Row>
    </>
  );
}

/** The Device ID row, with how to check it is really them. */
export function DeviceIdRow({ t, contact }: { t: Dictionary; contact: Contact }) {
  const hint = t.peopleCompareId;
  return (
    <Row label={t.peopleDeviceId} description={hint}>
      <Fingerprint nodeId={contact.node_id} copy title={hint} />
    </Row>
  );
}

export function PersonDetail({
  t,
  locale,
  contact,
  status,
  sends,
  transfers,
  dropHover,
  presenceHidden,
  onChanged,
  onRemoved,
  onPick,
  onOpenPrivacy,
  renameTick,
  limitBytes,
  onOpenReceiving,
}: PersonDetailProps & {
  /** F2 in the list: start renaming. */
  renameTick: number;
  /** `receive.auto_accept_max_bytes`. */
  limitBytes: number;
  onOpenReceiving: () => void;
}) {
  const [renaming, setRenaming] = useState(false);
  const [draft, setDraft] = useState(contact.name);
  const [nameProblem, setNameProblem] = useState<Problem | null>(null);
  const [emptyName, setEmptyName] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  const [savingAccept, setSavingAccept] = useState<boolean | null>(null);
  const [acceptProblem, setAcceptProblem] = useState<Problem | null>(null);
  const [actionProblem, setActionProblem] = useState<Problem | null>(null);
  const saving = useRef(false);

  function startRename() {
    setDraft(contact.name);
    setNameProblem(null);
    setEmptyName(false);
    setRenaming(true);
  }
  const firstTick = useRef(renameTick);
  useEffect(() => {
    if (renameTick !== firstTick.current) startRename();
    // Only a new press of F2 starts it, not the contact changing.
  }, [renameTick]);
  useEffect(() => {
    if (!renaming) return;
    field.current?.focus();
    field.current?.select();
  }, [renaming]);

  async function saveName() {
    if (saving.current) return;
    const name = draft.trim();
    if (!name) {
      setEmptyName(true);
      field.current?.focus();
      return;
    }
    if (name === contact.name) {
      setRenaming(false);
      return;
    }
    saving.current = true;
    try {
      onChanged(await api.renameContact(contact.id, name));
      setRenaming(false);
    } catch (error) {
      setNameProblem(toProblem(error));
      field.current?.focus();
    } finally {
      saving.current = false;
    }
  }

  async function setAccept(next: boolean) {
    if (savingAccept !== null) return;
    setAcceptProblem(null);
    setSavingAccept(next);
    try {
      onChanged(await api.setContactAutoAccept(contact.id, next));
    } catch (error) {
      setAcceptProblem(toProblem(error));
    } finally {
      setSavingAccept(null);
    }
  }

  const block = useAction(async () => {
    onChanged(await api.blockContact(contact.id));
    announce(fmt(t.peopleBlockedAnnounce, { name: contact.name }));
  });

  const accept = savingAccept ?? contact.auto_accept;
  const titleField = renaming ? (
    <div className="lt-people-rename">
      <Field
        ref={field}
        width="lg"
        aria-label={t.peopleRename}
        aria-invalid={emptyName || undefined}
        maxLength={NAME_MAX}
        value={draft}
        onChange={(e) => {
          setDraft(e.target.value);
          setEmptyName(false);
          setNameProblem(null);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !isImeEnter(e)) {
            e.preventDefault();
            void saveName();
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            setRenaming(false);
          }
        }}
        onBlur={() => {
          if (!emptyName) void saveName();
        }}
      />
      {emptyName && <StatusText tone="danger">{t.peopleEnterName}</StatusText>}
      {nameProblem && <ErrorText t={t} problem={nameProblem} />}
    </div>
  ) : undefined;

  return (
    <>
      <div className="lt-people-head-row">
        <PersonHead t={t} contact={contact} status={status} title={titleField} />
        {!renaming && (
          <PushButton className="lt-people-head-action" onClick={startRename} title="F2">
            {t.peopleRename}
          </PushButton>
        )}
      </div>
      {presenceHidden && (
        <p className="lt-note lt-people-note">
          {t.peoplePresenceHidden}{" "}
          <button type="button" className="lt-link lt-link-inline" onClick={onOpenPrivacy}>
            {t.peopleChangeSetting}
          </button>
        </p>
      )}

      <SendZone
        t={t}
        name={contact.name}
        target={`person:${contact.id}`}
        dropHover={dropHover}
        onPick={onPick}
      />
      <PeerSends
        t={t}
        locale={locale}
        peer={{ kind: "person", name: contact.name }}
        sends={sends}
        transfers={transfers}
      />

      <Section
        title={t.peopleReceiving}
        note={acceptProblem ? <ErrorText t={t} problem={acceptProblem} /> : undefined}
      >
        <Group>
          <Row
            label={fmt(t.peopleAlwaysAccept, { name: contact.name })}
            description={
              <>
                {fmt(t.peopleAlwaysAcceptDesc, { size: formatBytes(limitBytes) })}{" "}
                <button type="button" className="lt-link lt-link-inline" onClick={onOpenReceiving}>
                  {t.peopleChangeLimit}
                </button>
              </>
            }
          >
            <Toggle
              label={fmt(t.peopleAlwaysAccept, { name: contact.name })}
              checked={accept}
              disabled={savingAccept !== null}
              onChange={(v) => void setAccept(v)}
            />
          </Row>
        </Group>
      </Section>

      <Section title={t.peopleDetails}>
        <Group>
          <DeviceIdRow t={t} contact={contact} />
          <PersonFacts t={t} locale={locale} contact={contact} />
        </Group>
      </Section>

      {/* What cannot be undone in one click: the last group, one row per action. */}
      <Section>
        <Group>
          <Row label={fmt(t.peopleBlockNamed, { name: contact.name })} description={t.peopleBlockNote}>
            <ConfirmButton
              danger
              label={t.peopleBlockBtn}
              cancelLabel={t.cancel}
              confirmLabel={t.peopleBlock}
              onConfirm={async () => {
                await block.run();
              }}
            />
          </Row>
          <Row
            label={t.peopleRemoveFromPeople}
            description={fmt(t.peopleRemoveNote, { name: contact.name })}
          >
            <ConfirmButton
              danger
              label={t.peopleRemoveBtn}
              cancelLabel={t.cancel}
              confirmLabel={t.peopleRemove}
              onConfirm={async () => {
                setActionProblem(null);
                try {
                  await api.removeContact(contact.id);
                  announce(fmt(t.peopleRemovedAnnounce, { name: contact.name }));
                  onRemoved();
                } catch (error) {
                  setActionProblem(toProblem(error));
                }
              }}
            />
          </Row>
        </Group>
      </Section>
      {(actionProblem ?? block.problem) && (
        <ErrorText t={t} problem={(actionProblem ?? block.problem)!} />
      )}
    </>
  );
}
