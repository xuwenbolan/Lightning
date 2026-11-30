// What a window knows about the core: the bootstrap state and the lists it shows. Each window
// (main, quick-popup, quick-send) is its own webview with its own copy, so the copy is kept in
// step by events: a core event is merged into the list it concerns, and Rust says when the
// config changed, when events were dropped and when the window comes back on screen.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toProblem, type Problem } from "@/lib/errors";
import { useTauriEvent } from "@/lib/hooks";
import {
  devicesOutdated,
  Feed,
  patchTransferChannel,
  setClipboardPinned,
  upsertClipboard,
  upsertShare,
  upsertTransfer,
  withoutEndedTransfers,
  withoutShares,
} from "@/lib/sync";
import {
  api,
  currentWindowLabel,
  type AppBootstrapState,
  type AppConfig,
  type BridgeStatus,
  type ClipboardItem,
  type ConfigApplied,
  type Contact,
  type ContactPresence,
  type DevicePresence,
  type IncomingOffer,
  type OutboxItem,
  type OutgoingOffer,
  type ShareRecord,
  type StorageConfig,
  type TransferProgressEvent,
  type TrustedDevice,
  type WindowLabel,
} from "@/lib/tauri";

type ListName =
  | "shares"
  | "transfers"
  | "clipboard"
  | "devices"
  | "outbox"
  | "incoming"
  | "outgoing"
  | "bridge"
  | "contacts";

/** The lists each window renders; nothing else is fetched or kept for it. */
const NEEDS: Record<WindowLabel, readonly ListName[]> = {
  main: [
    "shares",
    "transfers",
    "clipboard",
    "devices",
    "outbox",
    "incoming",
    "outgoing",
    "bridge",
    // People: `usePeopleData` keeps them for this window (MainWindow merges them in).
  ],
  // The popup shows a strip for pending requests; Quick Send offers people as targets and
  // follows its sends (their offers, and the rows of sends still being prepared).
  "quick-popup": ["clipboard", "incoming"],
  "quick-send": ["devices", "contacts", "outgoing", "transfers"],
};

export interface CoreData {
  /** Null until the core has started and answered. */
  state: AppBootstrapState | null;
  shares: ShareRecord[];
  transfers: TransferProgressEvent[];
  clipboard: ClipboardItem[];
  devices: TrustedDevice[];
  presence: Record<string, DevicePresence>;
  outbox: OutboxItem[];
  /** Requests others made to this device, and this device's sends (main window only). */
  incoming: IncomingOffer[];
  outgoing: OutgoingOffer[];
  /** People this device knows (every state; blocked ones too), and who of them is online. */
  contacts: Contact[];
  contactPresence: Record<string, ContactPresence>;
  /** What the LAN bridge is doing; null until known (main window only). */
  bridge: BridgeStatus | null;
  /** Transfers the core found to be on a slow relay (`channel_advice`), by task id. */
  slowRelay: ReadonlySet<string>;
  /** A list could not be loaded; `reload` tries again. */
  loadProblem: Problem | null;
  reload: () => void;

  // What this window changed itself. No core event reports these, so the window applies the
  // result to its own copy (and refetches the one list when it cannot know the result).
  shareChanged: (share: ShareRecord) => void;
  refreshShares: () => Promise<void>;
  /** The core removed these ended shares' records. */
  sharesRemoved: (ids: string[]) => void;
  clipboardPinned: (id: string, pinned: boolean) => void;
  clipboardRemoved: (id: string) => void;
  refreshClipboard: () => Promise<void>;
  /** The core removed these ended transfers' records. */
  transfersRemoved: (taskIds: string[]) => void;
  deviceChanged: (device: TrustedDevice) => void;
  deviceRemoved: (id: string) => void;
  refreshDevices: () => Promise<void>;
  /** Ask the core to ping every desktop now instead of waiting for its timer. */
  pingDevices: () => Promise<void>;
  configSaved: (config: AppConfig, applied?: ConfigApplied) => void;
  /** The storage backends changed (they are saved by their own commands, not with the config). */
  storageSaved: (storage: StorageConfig) => void;
}

export function useCoreData(): CoreData {
  const label = useMemo(currentWindowLabel, []);
  const needs = NEEDS[label] ?? NEEDS.main;
  const wants = useCallback((list: ListName) => needs.includes(list), [needs]);

  const [state, setState] = useState<AppBootstrapState | null>(null);
  const [shares, setShares] = useState<ShareRecord[]>([]);
  const [transfers, setTransfers] = useState<TransferProgressEvent[]>([]);
  const [clipboard, setClipboard] = useState<ClipboardItem[]>([]);
  const [devices, setDevices] = useState<TrustedDevice[]>([]);
  const [presence, setPresence] = useState<Record<string, DevicePresence>>({});
  const [outbox, setOutbox] = useState<OutboxItem[]>([]);
  const [incoming, setIncoming] = useState<IncomingOffer[]>([]);
  const [outgoing, setOutgoing] = useState<OutgoingOffer[]>([]);
  const [bridge, setBridge] = useState<BridgeStatus | null>(null);
  const [contacts, setContacts] = useState<Contact[]>([]);
  const [contactPresence, setContactPresence] = useState<Record<string, ContactPresence>>({});
  const [slowRelay, setSlowRelay] = useState<ReadonlySet<string>>(new Set());
  const [loadProblem, setLoadProblem] = useState<Problem | null>(null);

  const feeds = useMemo(
    () => ({
      shares: new Feed<ShareRecord[]>([], api.listShares, setShares),
      transfers: new Feed<TransferProgressEvent[]>([], api.listTransfers, setTransfers),
      clipboard: new Feed<ClipboardItem[]>([], api.listClipboard, setClipboard),
      devices: new Feed<TrustedDevice[]>([], api.listDevices, setDevices),
      outbox: new Feed<OutboxItem[]>([], api.listOutbox, setOutbox),
      incoming: new Feed<IncomingOffer[]>([], api.listIncomingOffers, setIncoming),
      outgoing: new Feed<OutgoingOffer[]>([], api.listOutgoingOffers, setOutgoing),
      bridge: new Feed<BridgeStatus | null>(null, api.getBridgeStatus, setBridge),
      contacts: new Feed<Contact[]>([], api.listContacts, setContacts),
    }),
    [],
  );

  // A failed refresh leaves the list as it was; say so instead of showing stale data silently.
  const refresh = useCallback(
    (list: ListName) => feeds[list].refresh().catch((error) => setLoadProblem(toProblem(error))),
    [feeds],
  );

  // Read by the next report, which can arrive before React has rendered this one.
  const lastPresence = useRef<Record<string, DevicePresence>>({});
  const applyPresence = useCallback(
    (report: DevicePresence[]) => {
      const ids = feeds.devices.value.map((device) => device.id);
      if (devicesOutdated(ids, lastPresence.current, report)) void refresh("devices");
      lastPresence.current = Object.fromEntries(report.map((entry) => [entry.device_id, entry]));
      setPresence(lastPresence.current);
    },
    [feeds, refresh],
  );

  const pingDevices = useCallback(async () => {
    try {
      applyPresence(await api.refreshDevicePresence());
    } catch {
      // The core's own timer reports again within 30 s.
    }
  }, [applyPresence]);

  const loadState = useCallback(async () => {
    try {
      setState(await api.getAppState());
      return true;
    } catch {
      // The core failed to start. The shell says so in a native dialog and quits, so the
      // window just stays on its launch frame.
      return false;
    }
  }, []);

  const loadLists = useCallback(async () => {
    setLoadProblem(null);
    await Promise.all(needs.map(refresh));
    if (wants("devices")) {
      // The last report the core has, at once; then a fresh round, so the window does not
      // wait for the core's 30 s timer.
      await api.listDevicePresence().then(applyPresence, () => {});
      void pingDevices();
    }
    if (wants("contacts")) {
      await api.listContactPresence().then(
        (report) => setContactPresence(byContact(report)),
        () => {},
      );
    }
  }, [needs, wants, refresh, applyPresence, pingDevices]);

  const started = useRef(false);
  useEffect(() => {
    // Once per window; StrictMode's second run in development must not double the requests.
    if (started.current) return;
    started.current = true;
    void loadState().then((ok) => (ok ? loadLists() : undefined));
  }, [loadState, loadLists]);

  const maxHistory = state?.config.clipboard.max_history ?? 100;
  useTauriEvent(api.onCoreEvent, (ev) => {
    switch (ev.event) {
      case "transfer_progress": {
        const { event: _tag, ...transfer } = ev;
        if (wants("transfers")) feeds.transfers.apply((list) => upsertTransfer(list, transfer));
        break;
      }
      case "share_updated": {
        const { event: _tag, ...share } = ev;
        if (wants("shares")) feeds.shares.apply((list) => upsertShare(list, share));
        break;
      }
      case "clipboard_received": {
        const { event: _tag, ...item } = ev;
        if (wants("clipboard")) {
          feeds.clipboard.apply((list) => upsertClipboard(list, item, maxHistory));
        }
        break;
      }
      case "channel_advice":
        if (wants("transfers")) {
          feeds.transfers.apply((list) =>
            patchTransferChannel(list, ev.task_id, ev.channel, ev.rtt_ms),
          );
          if (ev.suggest_openlist) setSlowRelay((known) => new Set(known).add(ev.task_id));
        }
        break;
      case "update_ready":
        setState((s) => s && { ...s, pending_update_version: ev.version });
        break;
      case "device_presence":
        if (wants("devices")) applyPresence(ev.devices);
        break;
      case "outbox_updated":
        if (wants("outbox")) feeds.outbox.apply(() => ev.items);
        break;
      case "offers_updated":
        if (wants("incoming")) feeds.incoming.apply(() => ev.incoming);
        if (wants("outgoing")) feeds.outgoing.apply(() => ev.outgoing);
        break;
      case "bridge_status":
        if (wants("bridge")) feeds.bridge.apply(() => ev.status);
        break;
      // A new device arrives as `lightning://devices-changed` from the shell as well.
      case "contacts_updated":
        if (wants("contacts")) feeds.contacts.apply(() => ev.contacts);
        break;
      case "contact_presence":
        if (wants("contacts")) setContactPresence(byContact(ev.contacts));
        break;
      case "invite_accepted":
      case "phone_pairing":
        break;
    }
  });

  useTauriEvent(api.onUpdateStatus, (update) =>
    setState(
      (s) =>
        s && {
          ...s,
          update,
          pending_update_version: update.phase === "ready" ? update.version : null,
        },
    ),
  );
  // Theme, language, material and shortcuts changed, possibly in another window. The event
  // carries no config, so the state is fetched again.
  useTauriEvent(api.onConfigChanged, () => void loadState());
  useTauriEvent(
    api.onResync,
    () => void loadState().then((ok) => (ok ? loadLists() : undefined)),
  );
  // Device and clipboard changes made anywhere (this window, another one, a phone that
  // paired) are announced by the shell; the list is fetched again.
  useTauriEvent(api.onDevicesChanged, () => {
    if (state !== null && wants("devices")) void refresh("devices");
  });
  useTauriEvent(api.onClipboardChanged, () => {
    if (state !== null && wants("clipboard")) void refresh("clipboard");
  });
  // Presence goes stale while a window is hidden: catch up when it comes back on screen.
  useTauriEvent(api.onWindowShown, (shown) => {
    if (shown !== label || state === null) return;
    if (wants("clipboard")) void refresh("clipboard");
    if (wants("devices")) {
      void refresh("devices");
      void pingDevices();
    }
  });

  return {
    state,
    shares,
    transfers,
    clipboard,
    devices,
    presence,
    outbox,
    incoming,
    outgoing,
    bridge,
    contacts,
    contactPresence,
    slowRelay,
    loadProblem,
    reload: useCallback(() => void loadLists(), [loadLists]),
    shareChanged: useCallback(
      (share) => feeds.shares.apply((list) => upsertShare(list, share)),
      [feeds],
    ),
    refreshShares: useCallback(() => refresh("shares"), [refresh]),
    sharesRemoved: useCallback(
      (ids) => feeds.shares.apply((list) => withoutShares(list, ids)),
      [feeds],
    ),
    clipboardPinned: useCallback(
      (id, pinned) => feeds.clipboard.apply((list) => setClipboardPinned(list, id, pinned)),
      [feeds],
    ),
    clipboardRemoved: useCallback(
      (id) => feeds.clipboard.apply((list) => list.filter((item) => item.id !== id)),
      [feeds],
    ),
    refreshClipboard: useCallback(() => refresh("clipboard"), [refresh]),
    transfersRemoved: useCallback(
      (taskIds) => feeds.transfers.apply((list) => withoutEndedTransfers(list, taskIds)),
      [feeds],
    ),
    deviceChanged: useCallback(
      (device) =>
        feeds.devices.apply((list) =>
          list.some((row) => row.id === device.id)
            ? list.map((row) => (row.id === device.id ? device : row))
            : [device, ...list],
        ),
      [feeds],
    ),
    deviceRemoved: useCallback(
      (id) => feeds.devices.apply((list) => list.filter((row) => row.id !== id)),
      [feeds],
    ),
    refreshDevices: useCallback(() => refresh("devices"), [refresh]),
    pingDevices,
    configSaved: useCallback(
      (config, applied) =>
        setState((s) => {
          if (!s) return s;
          // `update_config` leaves storage alone, so the page's copy of it is not news.
          const next = { ...config, storage: s.config.storage };
          if (!applied) return { ...s, config: next };
          return { ...s, ...applied, config: next };
        }),
      [],
    ),
    storageSaved: useCallback(
      (storage) => setState((s) => (s ? { ...s, config: { ...s.config, storage } } : s)),
      [],
    ),
  };
}

const byContact = (report: ContactPresence[]) =>
  Object.fromEntries(report.map((entry) => [entry.contact_id, entry]));
