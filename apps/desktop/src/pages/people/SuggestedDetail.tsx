import { ErrorText } from "@/components/ErrorText";
import { ConfirmButton, Group, PushButton, Row, Section } from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { useAction } from "@/lib/hooks";
import { fmt } from "@/lib/i18n";
import { api } from "@/lib/tauri";
import { PeerSends } from "./PeerSends";
import { DeviceIdRow, PersonFacts, PersonHead, type PersonDetailProps } from "./PersonDetail";
import { SendZone } from "./SendZone";

/**
 * Someone files went to or came from, not one of the user's People yet. Who they are is not
 * confirmed, so the Device ID comes first. Sending to them makes them one of the People.
 */
export function SuggestedDetail({
  t,
  locale,
  contact,
  status,
  sends,
  transfers,
  dropHover,
  onChanged,
  onRemoved,
  onPick,
}: PersonDetailProps) {
  const add = useAction(async () => {
    onChanged(await api.addContact(contact.id));
    announce(fmt(t.peopleAddedAnnounce, { name: contact.name }));
  });
  const block = useAction(async () => {
    onChanged(await api.blockContact(contact.id));
    announce(fmt(t.peopleBlockedAnnounce, { name: contact.name }));
  });
  const remove = useAction(async () => {
    await api.removeContact(contact.id);
    onRemoved();
  });
  const problem = add.problem ?? block.problem ?? remove.problem;
  return (
    <>
      <PersonHead t={t} contact={contact} status={status} />
      <p className="lt-note lt-people-note">
        {contact.origin === "sent_to" ? t.peopleSuggestedSent : t.peopleSuggestedReceived}
      </p>
      <div className="lt-people-actions">
        <PushButton variant="primary" data-primary disabled={add.pending} onClick={() => add.run()}>
          {t.peopleAddToPeople}
        </PushButton>
      </div>
      {problem && <ErrorText t={t} problem={problem} />}

      <SendZone
        t={t}
        name={contact.name}
        target={`person:${contact.id}`}
        title={fmt(t.peopleDropHereSuggested, { name: contact.name })}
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

      <Section title={t.peopleDetails}>
        <Group>
          <DeviceIdRow t={t} contact={contact} />
          <PersonFacts t={t} locale={locale} contact={contact} />
        </Group>
      </Section>

      {/* Adding them is the one thing to do here; the rest is the last group. */}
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
          <Row label={t.peopleRemoveSuggestion} description={t.peopleRemoveSuggestionNote}>
            <PushButton
              className="lt-btn-danger"
              disabled={remove.pending}
              onClick={() => remove.run()}
            >
              {t.peopleRemoveBtnNow}
            </PushButton>
          </Row>
        </Group>
      </Section>
    </>
  );
}
