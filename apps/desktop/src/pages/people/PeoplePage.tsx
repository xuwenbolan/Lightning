import { useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, Laptop, Monitor, Plus, UserPlus } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { NoticeBar } from "@/components/NoticeBar";
import { Fingerprint } from "@/components/ui/Fingerprint";
import { MenuButton } from "@/components/ui/Menu";
import {
  EmptyState,
  Group,
  IconTile,
  PushButton,
  Row,
  Section,
  StatusDot,
  Toolbar,
} from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { toProblem, type Problem } from "@/lib/errors";
import { pickPaths } from "@/lib/files";
import { dictionaries, fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import {
  deviceLine,
  distinctNames,
  liveSendFor,
  neighbourAfterRemoval,
  peopleSections,
  personStatus,
  preparingFor,
  resultEndsAt,
  sendStatus,
  sendsFor,
  sortDevices,
  matchesQuery,
} from "@/lib/people";
import {
  channelLabel,
  hostPlatformLabel,
  isPhone,
  platformLabel,
  relativeTime,
} from "@/lib/present";
import {
  api,
  type AppBootstrapState,
  type BridgeStatus,
  type Contact,
  type OutgoingOffer,
  type TrustedDevice,
} from "@/lib/tauri";
import { isMod, modalOpen, shortcut } from "@/lib/utils";
import type { SettingsCategory } from "@/pages/SettingsPage";
import type { CoreData } from "@/state/core-data";
import type { PeopleData } from "@/state/people";
import type { TransferSession } from "@/state/transfer";
import { DeviceDetail } from "../devices/DeviceDetail";
import { BlockedDetail } from "./BlockedDetail";
import { PeopleList, type ListRow, type ListSections } from "./PeopleList";
import { PersonDetail } from "./PersonDetail";
import { SuggestedDetail } from "./SuggestedDetail";
import { useDelayed } from "./useDelayed";
import type { PeopleSelection, PeopleView } from "./view";

/** Re-renders when the soonest shown result ("Delivered", "Not accepted") should go. */
function useResultClock(outgoing: OutgoingOffer[]): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const ends = outgoing
      .map(resultEndsAt)
      .filter((at): at is number => at !== null && at > Date.now());
    if (ends.length === 0) return;
    const timer = window.setTimeout(() => setNow(Date.now()), Math.min(...ends) - Date.now() + 50);
    return () => window.clearTimeout(timer);
  }, [outgoing, now]);
  return now;
}

/**
 * Devices & People: one list of this device, the user's devices, their People, suggestions
 * and blocked people, with the selection's detail beside it.
 */
export function PeoplePage({
  locale,
  state,
  data,
  people,
  session,
  view,
  onViewChange,
  dropHover,
  onOpenSettings,
}: {
  locale: SupportedLocale;
  state: AppBootstrapState;
  data: CoreData;
  people: PeopleData;
  session: Pick<TransferSession, "sendTo">;
  view: PeopleView;
  onViewChange: (patch: Partial<PeopleView>) => void;
  dropHover: string | null | undefined;
  onOpenSettings: (category: SettingsCategory, fieldId?: string) => void;
}) {
  const t = dictionaries[locale];
  const { devices, presence, outgoing, transfers } = data;
  const { contacts, presence: contactPresence } = people;
  const { platform } = state;
  const now = useResultClock(outgoing);
  const rel = (iso: string) => relativeTime(locale, iso);
  const channel = (kind: Parameters<typeof channelLabel>[1]) => channelLabel(t, kind);
  const [query, setQuery] = useState("");
  const [sendProblem, setSendProblem] = useState<Problem | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const limitBytes = state.config.receive.auto_accept_max_bytes;
  const presenceHidden = !state.config.privacy.share_presence;

  // Skeleton rows only when the first lists take longer than 300 ms.
  const loading = useDelayed(!people.loaded, 300);

  const sections = useMemo<
    ListSections & { orderedDevices: TrustedDevice[]; byKey: Map<string, ListRow> }
  >(() => {
    const split = peopleSections(contacts, contactPresence);
    const orderedDevices = sortDevices(devices, presence);
    const names = distinctNames(
      [
        ...orderedDevices.map((d) => ({
          id: d.id,
          name: d.name,
          platform: d.platform,
          nodeId: d.iroh_node_id,
        })),
        ...contacts.map((c) => ({
          id: c.id,
          name: c.name,
          platform: c.platform,
          nodeId: c.node_id,
        })),
      ],
      (p) => platformLabel(t, p),
    );
    const q = query;
    const deviceRow = (d: TrustedDevice): ListRow => {
      const live = isPhone(d) ? undefined : liveSendFor(outgoing, "device", d.id, now);
      const status = deviceLine(
        t,
        rel,
        d,
        presence[d.id],
        sendStatus(live, transfers, preparingFor(transfers, d.id)),
        channel,
      );
      return {
        key: `device:${d.id}`,
        selection: { kind: "device", id: d.id },
        label: names.get(d.id) ?? d.name,
        status,
        // A desktop that removed this one takes nothing; a phone's files wait in its queue.
        dropTarget: presence[d.id]?.not_trusted_back ? undefined : `device:${d.id}`,
        device: d,
      };
    };
    const personRow = (c: Contact): ListRow => {
      const live = liveSendFor(outgoing, "person", c.id, now);
      return {
        key: `person:${c.id}`,
        selection: { kind: "person", id: c.id },
        label: names.get(c.id) ?? c.name,
        status: personStatus(
          t,
          rel,
          c,
          contactPresence[c.id],
          sendStatus(live, transfers, preparingFor(transfers, c.id)),
        ),
        dropTarget: c.state === "blocked" ? undefined : `person:${c.id}`,
        contact: c,
      };
    };
    const keep = (row: ListRow) =>
      matchesQuery(q, row.label, row.contact?.asserted_name, row.device?.name);
    const deviceRows = orderedDevices.map(deviceRow);
    const peopleRows = [...split.people, ...split.suggested, ...split.blocked].map(personRow);
    return {
      orderedDevices,
      // Every row by key, search or not: the detail of the selection needs its status.
      byKey: new Map([...deviceRows, ...peopleRows].map((row) => [row.key, row])),
      self: {
        key: "self",
        selection: { kind: "self" },
        label: state.config.device_name,
        status: { tone: "none", text: hostPlatformLabel(t, platform) },
        self: true,
      },
      devices: deviceRows.filter(keep),
      people: peopleRows.filter((r) => r.contact?.state === "accepted").filter(keep),
      suggested: peopleRows.filter((r) => r.contact?.state === "suggested").filter(keep),
      blocked: peopleRows.filter((r) => r.contact?.state === "blocked").filter(keep),
    };
    // `t`, `rel` and `channel` follow `locale`.
  }, [
    contacts,
    contactPresence,
    devices,
    presence,
    outgoing,
    transfers,
    now,
    query,
    locale,
    platform,
    state.config.device_name,
  ]);

  const accepted = contacts.filter((c) => c.state === "accepted");
  const fallback: PeopleSelection = sections.orderedDevices[0]
    ? { kind: "device", id: sections.orderedDevices[0].id }
    : accepted[0]
      ? { kind: "person", id: accepted[0].id }
      : { kind: "people-empty" };
  let selection: PeopleSelection = view.selection ?? fallback;
  const chosen = selection;
  const selectedDevice =
    chosen.kind === "device" ? devices.find((d) => d.id === chosen.id) : undefined;
  const selectedContact =
    chosen.kind === "person" ? contacts.find((c) => c.id === chosen.id) : undefined;
  // The device or person chosen went away (removed elsewhere): show the default instead.
  if (
    (selection.kind === "device" && !selectedDevice) ||
    (selection.kind === "person" && !selectedContact)
  ) {
    selection = fallback;
  }
  const select = (next: PeopleSelection) => onViewChange({ selection: next });

  const selectAfterRemoval = (key: string) => {
    // The neighbour among the rows on screen: the blocked ones sit in a closed disclosure,
    // unless the row that went was one of them.
    const blockedGone = sections.blocked.some((row) => row.key === key);
    const order = [
      sections.self,
      ...sections.devices,
      ...sections.people,
      ...sections.suggested,
      ...(blockedGone ? sections.blocked : []),
    ].map((row) => row.key);
    const next = neighbourAfterRemoval(order, key);
    const row = [
      sections.self,
      ...sections.devices,
      ...sections.people,
      ...sections.suggested,
      ...sections.blocked,
    ].find((r) => r.key === next);
    select(row ? { ...row.selection, focus: true } : { kind: "self", focus: true });
  };

  async function pickAndSend(
    target: { device?: TrustedDevice; contact?: Contact },
    folder: boolean,
  ) {
    const picked = await pickPaths(folder);
    if (picked.length === 0) return;
    const paths = picked.map((p) => p.path);
    setSendProblem(null);
    if (target.device) {
      await session.sendTo({ kind: "device", device: target.device }, paths);
      return;
    }
    if (!target.contact) return;
    try {
      await api.sendToContact(target.contact.id, paths);
      announce(fmt(t.peopleSentAnnounce, { name: target.contact.name }));
    } catch (error) {
      setSendProblem(toProblem(error));
    }
  }

  const removeSuggestion = async (contact: Contact) => {
    try {
      await api.removeContact(contact.id);
      people.contactRemoved(contact.id);
      selectAfterRemoval(`person:${contact.id}`);
    } catch (error) {
      setSendProblem(toProblem(error));
    }
  };
  const addSuggestion = async (contact: Contact) => {
    try {
      people.contactChanged(await api.addContact(contact.id));
      announce(fmt(t.peopleAddedAnnounce, { name: contact.name }));
    } catch (error) {
      setSendProblem(toProblem(error));
    }
  };

  // ⌘F: search; ⌘O / ⇧⌘O: send to the selected person or desktop.
  const keys = useRef({ selectedDevice, selectedContact, pickAndSend });
  keys.current = { selectedDevice, selectedContact, pickAndSend };
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      // A sheet above the page (an invite, a request's details) has the keyboard.
      if (!isMod(e) || e.altKey || modalOpen()) return;
      const key = e.key.toLowerCase();
      if (key === "f" && !e.shiftKey) {
        if (!searchRef.current) return;
        e.preventDefault();
        searchRef.current.focus();
        searchRef.current.select();
      } else if (key === "o") {
        const { selectedDevice: device, selectedContact: contact } = keys.current;
        const desktop = device && !isPhone(device) ? device : undefined;
        const person = contact && contact.state !== "blocked" ? contact : undefined;
        if (!desktop && !person) return;
        e.preventDefault();
        void keys.current.pickAndSend({ device: desktop, contact: person }, e.shiftKey);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const openInvite = (invite: "person" | "device") =>
    onViewChange({ sheet: { kind: "invite", invite, segment: "computer" } });
  const addMenu = [
    {
      id: "person",
      label: t.peopleInvitePerson,
      shortcut: shortcut("N"),
      onSelect: () => openInvite("person"),
    },
    {
      id: "device",
      label: t.addDeviceEllipsis,
      shortcut: shortcut("N", { shift: true }),
      onSelect: () => openInvite("device"),
    },
    {
      id: "enter",
      label: t.peopleEnterInvite,
      onSelect: () => onViewChange({ sheet: { kind: "enter", code: "" } }),
    },
  ];

  const focusPrimary = () =>
    document.querySelector<HTMLElement>(".lt-split-detail [data-primary]:not(:disabled)")?.focus();

  const selectedRow =
    selection.kind === "device" || selection.kind === "person"
      ? sections.byKey.get(`${selection.kind}:${selection.id}`)
      : undefined;
  const contactSends = (c: Contact) => sendsFor(outgoing, "person", c.id, now);

  return (
    <div className="lt-page">
      <Toolbar title={t.navDevices}>
        <MenuButton label={t.peopleAdd} items={addMenu} className="lt-btn">
          <Plus className="h-3.5 w-3.5" strokeWidth={2} aria-hidden />
          {t.peopleAdd}
          <ChevronDown className="h-3 w-3" strokeWidth={2} aria-hidden />
        </MenuButton>
      </Toolbar>

      {people.problem && (
        <NoticeBar tone="danger" action={t.tryAgain} onAction={people.reload}>
          {t.loadFailed} <ErrorText t={t} problem={people.problem} />
        </NoticeBar>
      )}

      <div className="lt-split">
        <PeopleList
          t={t}
          platform={platform}
          sections={sections}
          query={query}
          onQuery={setQuery}
          selection={selection}
          onSelect={(next) => {
            setSendProblem(null);
            select(next);
          }}
          dropHover={dropHover}
          loading={loading}
          searchRef={searchRef}
          onEnter={focusPrimary}
          onRemoveSuggestion={(c) => void removeSuggestion(c)}
          onRename={() => onViewChange({ renameTick: view.renameTick + 1 })}
          onAddSuggestion={(c) => void addSuggestion(c)}
        />

        <div className="lt-split-detail">
          <div className="lt-column">
            {sendProblem && <ErrorText t={t} problem={sendProblem} className="lt-people-problem" />}
            {!people.loaded && !devices.length ? null : selection.kind === "device" &&
              selectedDevice ? (
              <DeviceDetail
                key={selectedDevice.id}
                t={t}
                locale={locale}
                device={selectedDevice}
                label={selectedRow?.label ?? selectedDevice.name}
                status={selectedRow?.status ?? { tone: "none", text: "" }}
                presence={presence[selectedDevice.id]}
                outbox={data.outbox}
                sends={sendsFor(outgoing, "device", selectedDevice.id, now)}
                transfers={transfers}
                limitBytes={limitBytes}
                dropHover={dropHover === `device:${selectedDevice.id}`}
                data={data}
                onRemoved={() => selectAfterRemoval(`device:${selectedDevice.id}`)}
                onRelink={async (device) => {
                  const code = await api.relinkPhone(device.id);
                  onViewChange({
                    sheet: { kind: "invite", invite: "device", segment: "phone" },
                    pairing: { code, name: device.name, expired: false },
                    shortcut: null,
                  });
                }}
                onPick={(folder) => void pickAndSend({ device: selectedDevice }, folder)}
                onAddDevice={() => openInvite("device")}
              />
            ) : selection.kind === "person" && selectedContact ? (
              <ContactDetail
                key={selectedContact.id}
                t={t}
                locale={locale}
                contact={selectedContact}
                row={selectedRow}
                people={people}
                sends={contactSends(selectedContact)}
                data={data}
                dropHover={dropHover}
                presenceHidden={presenceHidden}
                limitBytes={limitBytes}
                renameTick={view.renameTick}
                onRemoved={() => {
                  people.contactRemoved(selectedContact.id);
                  selectAfterRemoval(`person:${selectedContact.id}`);
                }}
                onPick={(folder) => void pickAndSend({ contact: selectedContact }, folder)}
                onOpenSettings={onOpenSettings}
              />
            ) : selection.kind === "people-empty" ? (
              <PeopleEmpty
                t={t}
                onInvite={() => openInvite("person")}
                onEnter={() => onViewChange({ sheet: { kind: "enter", code: "" } })}
              />
            ) : (
              <SelfDetail
                t={t}
                name={state.config.device_name}
                nodeId={state.node_id}
                platform={platform}
                bridge={data.bridge}
                onAddDevice={() => openInvite("device")}
              />
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

function ContactDetail({
  t,
  locale,
  contact,
  row,
  people,
  sends,
  data,
  dropHover,
  presenceHidden,
  limitBytes,
  renameTick,
  onRemoved,
  onPick,
  onOpenSettings,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  contact: Contact;
  row: ListRow | undefined;
  people: PeopleData;
  sends: OutgoingOffer[];
  data: CoreData;
  dropHover: string | null | undefined;
  presenceHidden: boolean;
  limitBytes: number;
  renameTick: number;
  onRemoved: () => void;
  onPick: (folder: boolean) => void;
  onOpenSettings: (category: SettingsCategory, fieldId?: string) => void;
}) {
  const props = {
    t,
    locale,
    contact,
    status: row?.status ?? { tone: "none" as const, text: "" },
    presence: people.presence[contact.id],
    sends,
    transfers: data.transfers,
    dropHover: dropHover === `person:${contact.id}`,
    presenceHidden,
    onChanged: people.contactChanged,
    onRemoved,
    onPick,
    onOpenPrivacy: () => onOpenSettings("privacy"),
  };
  if (contact.state === "suggested") return <SuggestedDetail {...props} />;
  if (contact.state === "blocked") return <BlockedDetail {...props} />;
  return (
    <PersonDetail
      {...props}
      renameTick={renameTick}
      limitBytes={limitBytes}
      onOpenReceiving={() => onOpenSettings("files", "set-auto-accept")}
    />
  );
}

/** What People are for, while there are none. */
function PeopleEmpty({
  t,
  onInvite,
  onEnter,
}: {
  t: Dictionary;
  onInvite: () => void;
  onEnter: () => void;
}) {
  return (
    <EmptyState icon={UserPlus} title={t.peopleEmptyTitle} description={t.peopleEmptyBody}>
      <PushButton variant="primary" data-primary onClick={onInvite}>
        {t.peopleInvitePerson}
      </PushButton>
      <button type="button" className="lt-link" onClick={onEnter}>
        {t.peopleHaveCode}
      </button>
    </EmptyState>
  );
}

function SelfDetail({
  t,
  name,
  nodeId,
  platform,
  bridge,
  onAddDevice,
}: {
  t: Dictionary;
  name: string;
  nodeId: string;
  platform: string;
  bridge: BridgeStatus | null;
  onAddDevice: () => void;
}) {
  const Icon = platform === "macos" ? Laptop : Monitor;
  // Idle: on, and starts when a phone is paired. Only "off" and "failed" keep phones out.
  const bridgeUsable = bridge !== null && (bridge.state === "running" || bridge.state === "idle");
  return (
    <>
      <div className="lt-detail-head">
        <IconTile icon={Icon} size="lg" />
        <div className="min-w-0">
          <h3 className="lt-detail-title lt-truncate" title={name}>
            {name}
          </h3>
          <div className="lt-list-item-sub">
            {hostPlatformLabel(t, platform)} · {t.thisDeviceSub}
          </div>
        </div>
      </div>
      <Section title={t.deviceCodeTitle} note={t.deviceCodeNote}>
        <Group>
          <Row label={t.deviceIdLabel} description={t.peopleSelfIdNote}>
            <Fingerprint nodeId={nodeId} copy />
          </Row>
          <Row label={t.addDevice}>
            <PushButton data-primary onClick={onAddDevice}>
              {t.addDeviceEllipsis}
            </PushButton>
          </Row>
        </Group>
      </Section>
      <Section title={t.iosAccessTitle}>
        <Group>
          <Row label={t.iosAccessLabel} description={t.iosAccessDesc}>
            <span className="lt-secondary inline-flex items-center gap-1.5">
              <StatusDot tone={bridgeUsable ? "ok" : "off"} />
              {bridgeUsable ? t.bridgeReady : t.bridgeOff}
            </span>
          </Row>
        </Group>
      </Section>
    </>
  );
}
