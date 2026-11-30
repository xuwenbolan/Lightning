import { ErrorText } from "@/components/ErrorText";
import { ConfirmButton, Group, PushButton, Row, Section } from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { useAction } from "@/lib/hooks";
import { fmt } from "@/lib/i18n";
import { api } from "@/lib/tauri";
import { DeviceIdRow, PersonFacts, PersonHead, type PersonDetailProps } from "./PersonDetail";

/** A blocked person: who they were, and the two ways out (unblock, forget). Nothing to send. */
export function BlockedDetail({
  t,
  locale,
  contact,
  status,
  onChanged,
  onRemoved,
}: PersonDetailProps) {
  const unblock = useAction(async () => {
    onChanged(await api.addContact(contact.id));
    announce(fmt(t.peopleUnblockedAnnounce, { name: contact.name }));
  });
  const remove = useAction(async () => {
    await api.removeContact(contact.id);
    onRemoved();
  });
  const problem = unblock.problem ?? remove.problem;
  return (
    <>
      <PersonHead t={t} contact={contact} status={status} />
      <Section title={t.peopleDetails}>
        <Group>
          <DeviceIdRow t={t} contact={contact} />
          <PersonFacts t={t} locale={locale} contact={contact} />
        </Group>
      </Section>
      {/* The two ways out, as the last group: one row per action. */}
      <Section>
        <Group>
          <Row
            label={fmt(t.peopleUnblockNamed, { name: contact.name })}
            description={t.peopleUnblockNote}
          >
            <PushButton disabled={unblock.pending} onClick={() => unblock.run()}>
              {t.peopleUnblock}
            </PushButton>
          </Row>
          <Row label={t.peopleRemoveBlocked} description={t.peopleRemoveBlockedNote}>
            <ConfirmButton
              danger
              disabled={remove.pending}
              label={t.peopleRemoveBtn}
              cancelLabel={t.cancel}
              confirmLabel={t.peopleRemove}
              onConfirm={async () => {
                await remove.run();
              }}
            />
          </Row>
        </Group>
      </Section>
      {problem && <ErrorText t={t} problem={problem} />}
    </>
  );
}
