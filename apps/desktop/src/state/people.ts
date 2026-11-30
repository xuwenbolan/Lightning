// The People this device knows (accepted, suggested, blocked) and their presence, kept in step
// by `contacts_updated` and `contact_presence`. Any window can use it; the main window does.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toProblem, type Problem } from "@/lib/errors";
import { useTauriEvent } from "@/lib/hooks";
import { personById, recentTargets } from "@/lib/people";
import { api, currentWindowLabel, type Contact, type ContactPresence } from "@/lib/tauri";

export { personById, recentTargets };

export interface PeopleData {
  contacts: Contact[];
  /** By contact id. A person not measured yet (or while this device hides its presence) has
   *  no entry: show no dot for them. */
  presence: Record<string, ContactPresence>;
  /** The first list has arrived (or failed). */
  loaded: boolean;
  problem: Problem | null;
  reload: () => void;
  /** This window changed a contact (rename, toggle): apply the answer before the event. */
  contactChanged: (contact: Contact) => void;
  contactRemoved: (id: string) => void;
}

export function usePeopleData(): PeopleData {
  const label = useMemo(currentWindowLabel, []);
  const [contacts, setContacts] = useState<Contact[]>([]);
  const [presence, setPresence] = useState<Record<string, ContactPresence>>({});
  const [loaded, setLoaded] = useState(false);
  const [problem, setProblem] = useState<Problem | null>(null);
  // An event can overtake an answer; the newer list wins. The two lists have their own
  // events, so each has its own count.
  const version = useRef(0);
  const presenceVersion = useRef(0);

  const load = useCallback(async () => {
    const asked = ++version.current;
    const askedPresence = ++presenceVersion.current;
    setProblem(null);
    // Presence is a hint: when it cannot be read, the dots shown stay as they are.
    void api.listContactPresence().then(
      (measured) => {
        if (askedPresence === presenceVersion.current) setPresence(byId(measured));
      },
      () => {},
    );
    try {
      const list = await api.listContacts();
      if (asked !== version.current) return;
      setContacts(list);
    } catch (error) {
      if (asked === version.current) setProblem(toProblem(error));
    } finally {
      if (asked === version.current) setLoaded(true);
    }
  }, []);

  const started = useRef(false);
  useEffect(() => {
    if (started.current) return;
    started.current = true;
    void load();
  }, [load]);

  useTauriEvent(api.onCoreEvent, (ev) => {
    if (ev.event === "contacts_updated") {
      version.current++;
      setContacts(ev.contacts);
      setLoaded(true);
    } else if (ev.event === "contact_presence") {
      presenceVersion.current++;
      setPresence(byId(ev.contacts));
    }
  });
  useTauriEvent(api.onResync, () => void load());
  useTauriEvent(api.onWindowShown, (shown) => {
    if (shown === label) void load();
  });

  return {
    contacts,
    presence,
    loaded,
    problem,
    reload: useCallback(() => void load(), [load]),
    contactChanged: useCallback((contact: Contact) => {
      version.current++;
      setContacts((list) =>
        list.some((c) => c.id === contact.id)
          ? list.map((c) => (c.id === contact.id ? contact : c))
          : [contact, ...list],
      );
    }, []),
    contactRemoved: useCallback((id: string) => {
      version.current++;
      setContacts((list) => list.filter((c) => c.id !== id));
    }, []),
  };
}

function byId(list: ContactPresence[]): Record<string, ContactPresence> {
  return Object.fromEntries(list.map((entry) => [entry.contact_id, entry]));
}
