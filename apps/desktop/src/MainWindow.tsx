import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowUpDown,
  CircleArrowUp,
  Clipboard,
  History,
  Settings,
  Users,
} from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { Logo } from "@/components/Logo";
import { NoticeBar } from "@/components/NoticeBar";
import { RequestBar, requestSender } from "@/components/requests/RequestBar";
import { RequestDetailsSheet } from "@/components/requests/RequestDetailsSheet";
import { CountBadge } from "@/components/ui/CountBadge";
import { StartupNotices } from "@/components/StartupNotices";
import { StatusDot } from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { useFileDrop, useLatest, useTauriEvent } from "@/lib/hooks";
import { dictionaries, fmt, plural, type SupportedLocale } from "@/lib/i18n";
import { localProblem, type Problem } from "@/lib/errors";
import { extractDeviceCode, extractInvite, extractShareLink } from "@/lib/links";
import {
  api,
  defaultStorage,
  type AppBootstrapState,
  type OutgoingOffer,
  type PairedPeer,
  type StartupNotice,
} from "@/lib/tauri";
import { pickPaths } from "@/lib/files";
import { isMac, isMod, shortcut } from "@/lib/utils";
import { ActivityPage, type ActivityHighlight } from "@/pages/ActivityPage";
import type { SettingsTarget } from "@/lib/errors";
import { ClipboardPage } from "@/pages/ClipboardPage";
import { DevicesPage, INITIAL_DEVICES_VIEW, type DevicesView } from "@/pages/DevicesPage";
import { PeopleSheets, withdrawReplaced } from "@/pages/people/PeopleSheets";
import { replaceSheet, type PeopleSheet } from "@/pages/people/view";
import { SendPage } from "@/pages/SendPage";
import { SettingsPage, type SettingsCategory } from "@/pages/SettingsPage";
import type { CoreData } from "@/state/core-data";
import { usePeopleData } from "@/state/people";
import { removedBack, type SendTarget } from "@/state/requests-model";
import { RequestCenterContext, useRequestCenter } from "@/state/requests";
import { useTransferSession } from "@/state/transfer";

export type NavKey = "send" | "activity" | "clipboard" | "devices" | "settings";

const NAV_ORDER: NavKey[] = ["send", "activity", "clipboard", "devices", "settings"];

/** The Settings category each topic of an error's "Open Settings" is in. */
const SETTINGS_FOR: Record<SettingsTarget, SettingsCategory> = {
  storage: "storage",
  files: "files",
  network: "network",
  // The phone connection (bridge) settings are in Advanced.
  phone: "advanced",
  updates: "updates",
};

/** The main window after onboarding: sidebar, the five pages, and what lives above them. */
export function MainWindow({
  locale,
  state,
  data: core,
}: {
  locale: SupportedLocale;
  state: AppBootstrapState;
  data: CoreData;
}) {
  const t = dictionaries[locale];
  // People come from one place in this window (`usePeopleData`, which also knows whether the
  // list loaded); the pages that take `CoreData` see the same lists.
  const people = usePeopleData();
  const data = useMemo<CoreData>(
    () => ({ ...core, contacts: people.contacts, contactPresence: people.presence }),
    [core, people.contacts, people.presence],
  );
  const { devices, presence } = data;
  const [nav, setNav] = useState<NavKey>("send");
  // Page state that has to survive a visit to another page lives here: the transfer in
  // progress, the device being paired, the settings category a link points at.
  const session = useTransferSession(data.shareChanged);
  const [devicesView, setDevicesView] = useState<DevicesView>(INITIAL_DEVICES_VIEW);
  const changeDevicesView = useCallback(
    (patch: Partial<DevicesView>) => setDevicesView((view) => ({ ...view, ...patch })),
    [],
  );
  /** Something pasted outside a field that Lightning cannot use (a 0.1.0 device code). */
  const [pasteProblem, setPasteProblem] = useState<Problem | null>(null);
  const [settingsCategory, setSettingsCategory] = useState<SettingsCategory>("general");
  // Requests and direct sends: the bar, the details sheet, and what was done to them here.
  const requests = useRequestCenter({
    t,
    locale,
    incoming: data.incoming,
    outgoing: data.outgoing,
    onShare: data.shareChanged,
  });
  const [notices, setNotices] = useState<StartupNotice[]>([]);
  /** Files dragged over the window: `null` anywhere, or the `data-drop-target` under them. */
  const [dropHover, setDropHover] = useState<string | null | undefined>(undefined);

  // Going to a page from the keyboard, a paste or a drop takes focus along, so the next key
  // press acts on the new page. A click on the sidebar leaves focus on the sidebar item.
  const moveFocus = useRef(false);
  const go = useCallback((key: NavKey) => {
    moveFocus.current = true;
    setNav(key);
  }, []);
  useEffect(() => {
    if (!moveFocus.current) return;
    moveFocus.current = false;
    const page = document.querySelector("main");
    // A page that focused something itself (the search field, the link field) keeps it.
    if (page && !page.contains(document.activeElement)) {
      page.querySelector<HTMLElement>(".lt-title")?.focus();
    }
  }, [nav]);

  // Adding someone happens in a sheet above the current page: an invite of this device's
  // (⌘N for a person, ⇧⌘N for a device), or someone else's invite (pasted, or typed).
  // A sheet replaced this way goes like a closed one: a phone pairing code it showed is
  // withdrawn.
  const latestView = useLatest(devicesView);
  const openSheet = useCallback(
    (sheet: PeopleSheet) => {
      const replaced = replaceSheet(latestView.current, sheet);
      withdrawReplaced(replaced);
      setDevicesView((view) => ({ ...view, ...replaced.patch }));
    },
    [latestView],
  );
  const addDevice = useCallback(
    (code = "") =>
      openSheet(
        code ? { kind: "enter", code } : { kind: "invite", invite: "device", segment: "computer" },
      ),
    [openSheet],
  );
  const invitePerson = useCallback(
    () => openSheet({ kind: "invite", invite: "person", segment: "computer" }),
    [openSheet],
  );
  const showPeer = useCallback(
    (peer: Pick<PairedPeer, "kind" | "id">) => {
      setDevicesView((view) => ({
        ...view,
        selection: { kind: peer.kind === "device" ? "device" : "person", id: peer.id, focus: true },
      }));
      setNav("devices");
    },
    [],
  );
  /** The field a link into Settings is about (an element id), focused once it is shown. */
  const settingsField = useRef<string | null>(null);
  const openSettings = useCallback(
    (category: SettingsCategory, fieldId?: string) => {
      settingsField.current = fieldId ?? null;
      setSettingsCategory(category);
      go("settings");
    },
    [go],
  );
  useEffect(() => {
    const id = settingsField.current;
    if (nav !== "settings" || !id) return;
    settingsField.current = null;
    // After the page has put its own focus on the title.
    const frame = requestAnimationFrame(() => {
      const field = document.getElementById(id);
      field?.scrollIntoView({ block: "nearest" });
      field?.focus();
    });
    return () => cancelAnimationFrame(frame);
  }, [nav, settingsCategory]);

  // A clicked notification shows this window. "Files received" (and the like) names a page:
  // Activity scrolls to the row it was about and highlights it. A request names no page and is
  // brought into the request bar with focus on it, on whichever page is showing; the tray's
  // "Requests…" names none: the newest one.
  const [activityHighlight, setActivityHighlight] = useState<ActivityHighlight | null>(null);
  useTauriEvent(api.onNavigate, (request) => {
    if (request.label !== "main") return;
    if (!request.page) {
      const offerId = request.offer_id ?? requests.pending[0]?.id;
      requests.focusRequest(offerId);
      // On Activity its row is pointed out as well.
      if (nav === "activity" && offerId) {
        setActivityHighlight((last) => ({
          transferIds: [],
          offerId,
          seq: (last?.seq ?? 0) + 1,
        }));
      }
      return;
    }
    go(request.page);
    if (request.page === "activity") {
      setActivityHighlight((last) => ({
        transferIds: request.transfer_ids,
        offerId: request.offer_id ?? null,
        seq: (last?.seq ?? 0) + 1,
      }));
    }
  });
  /** Show a send target (a tile's "Show {name}") on the Devices & People page. */
  const showTarget = useCallback(
    (target: SendTarget) =>
      showPeer(
        target.kind === "device"
          ? { kind: "device", id: target.device.id }
          : { kind: "person", id: target.contact.id },
      ),
    [showPeer],
  );
  /** "Send Again" on a send that expired: the same files to the same device or person. */
  const sendAgain = (offer: OutgoingOffer) => {
    const device =
      offer.peer_kind === "device" ? devices.find((d) => d.id === offer.peer_id) : undefined;
    const contact =
      offer.peer_kind === "person" ? data.contacts.find((c) => c.id === offer.peer_id) : undefined;
    const target: SendTarget | undefined = device
      ? { kind: "device", device }
      : contact
        ? { kind: "person", contact }
        : undefined;
    if (target && offer.local_path) void session.sendTo(target, [offer.local_path]);
  };
  // Where an error's "Open Settings" leads (lib/errors.ts names the topic).
  const openSettingsFor = useCallback(
    (target: SettingsTarget) => openSettings(SETTINGS_FOR[target]),
    [openSettings],
  );

  const keys = useLatest({ focusRequest: requests.focusRequest, pending: requests.pending });
  // ⌘1…⌘5 switch sections; holding ⌘ reveals the shortcut hints in the sidebar.
  useEffect(() => {
    const root = document.documentElement;
    const setMod = (on: boolean) => (root.dataset.mod = on ? "true" : "false");
    function onKeyDown(e: KeyboardEvent) {
      setMod(isMod(e) && !e.shiftKey && !e.altKey);
      if (isMod(e) && !e.altKey && e.key.toLowerCase() === "n") {
        // ⌘N: Invite Person…; ⇧⌘N: Add Device…, from any page.
        e.preventDefault();
        if (e.shiftKey) addDevice();
        else invitePerson();
        return;
      }
      // ⇧⌘R: to the newest request waiting for an answer, wherever focus is.
      if (isMod(e) && e.shiftKey && !e.altKey && e.key.toLowerCase() === "r") {
        e.preventDefault();
        keys.current.focusRequest(keys.current.pending[0]?.id);
        return;
      }
      if (!isMod(e) || e.shiftKey || e.altKey) return;
      const idx = Number(e.key) - 1;
      if (idx >= 0 && idx < NAV_ORDER.length) {
        e.preventDefault();
        go(NAV_ORDER[idx]);
      } else if (e.key === ",") {
        // ⌘, is the platform-wide shortcut for Settings.
        e.preventDefault();
        go("settings");
      }
    }
    const onKeyUp = (e: KeyboardEvent) => setMod(isMod(e));
    const onBlur = () => setMod(false);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", onBlur);
    };
  }, [go, addDevice, invitePerson, keys]);

  // A share link or an invite pasted anywhere outside a text field goes where it belongs,
  // whichever page is showing. Text around it ("here you go: lightning://…") does not matter.
  const routes = useLatest({ session, addDevice, go, setPasteProblem });
  useEffect(() => {
    function onPaste(e: ClipboardEvent) {
      const target = e.target instanceof Element ? e.target : null;
      if (target?.closest("input, textarea, [contenteditable]")) return;
      const text = e.clipboardData?.getData("text") ?? "";
      const link = extractShareLink(text);
      const invite = link ? null : extractInvite(text);
      if (link) {
        e.preventDefault();
        routes.current.session.offerLink(link);
        routes.current.go("send");
      } else if (invite) {
        e.preventDefault();
        routes.current.addDevice(invite);
      } else if (extractDeviceCode(text)) {
        // 0.1.0's device codes no longer make anyone trusted; say what to do instead.
        e.preventDefault();
        routes.current.setPasteProblem(localProblem("old_device_code"));
      }
    }
    window.addEventListener("paste", onPaste);
    return () => window.removeEventListener("paste", onPaste);
  }, [routes]);

  // Files dropped anywhere in the window are taken: onto a device, they are sent to it;
  // anywhere else, they join the selection on the Transfer page.
  useFileDrop({
    onHover: setDropHover,
    onLeave: () => setDropHover(undefined),
    onDrop: (paths, target) => {
      const device = target?.startsWith("device:")
        ? devices.find((d) => `device:${d.id}` === target)
        : undefined;
      const contact = target?.startsWith("person:")
        ? data.contacts.find((c) => `person:${c.id}` === target && c.state !== "blocked")
        : undefined;
      if (device && !removedBack(presence[device.id])) {
        // Offline desktops take it too: the send waits until they are online. On Devices &
        // People the detail follows it; anywhere else the Transfer tile does.
        if (nav !== "devices") {
          session.setTab("send");
          go("send");
        }
        void session.sendTo({ kind: "device", device }, paths);
      } else if (contact) {
        // Like AirDrop: no confirmation; the tile and the sending strip follow it.
        if (nav !== "devices") {
          session.setTab("send");
          go("send");
        }
        void session.sendTo({ kind: "person", contact }, paths);
      } else {
        session.setTab("send");
        go("send");
        void session.addPaths(paths);
      }
    },
  });

  // A transfer that ends while another page (or another app) has the user's attention.
  useTauriEvent(api.onCoreEvent, (ev) => {
    if (ev.event !== "transfer_progress") return;
    if (ev.state === "completed") announce(fmt(t.announceTransferDone, { name: ev.name }));
    else if (ev.state === "failed") announce(fmt(t.announceTransferFailed, { name: ev.name }));
  });

  // What the core worked around at startup (a damaged config file, an unusable relay address).
  useEffect(() => {
    let alive = true;
    api.getStartupNotices().then(
      // Keeping a notice an event added meanwhile.
      (list) =>
        alive &&
        setNotices((shown) => [
          ...list,
          ...shown.filter((notice) => !list.some((other) => other.kind === notice.kind)),
        ]),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, []);
  // The same notice when the LAN root changes while the app runs (the computer was renamed).
  useTauriEvent(api.onCoreEvent, (ev) => {
    if (ev.event !== "ios_profile_outdated") return;
    setNotices((list) =>
      list.some((notice) => notice.kind === "ios_profile_outdated")
        ? list
        : [...list, { kind: "ios_profile_outdated" }],
    );
  });
  const dismissNotice = (notice: StartupNotice) =>
    setNotices((list) => list.filter((other) => other !== notice));

  const navItems: { key: NavKey; label: string; icon: typeof Settings }[] = [
    { key: "send", label: t.navSend, icon: ArrowUpDown },
    { key: "activity", label: t.navActivity, icon: History },
    { key: "clipboard", label: t.navClipboard, icon: Clipboard },
    { key: "devices", label: t.navDevices, icon: Users },
    { key: "settings", label: t.navSettings, icon: Settings },
  ];
  const onlineCount = devices.filter((d) => presence[d.id]?.online).length;
  const pendingCount = requests.pending.length;
  const detailsOffer = requests.details
    ? data.incoming.find((offer) => offer.id === requests.details?.id)
    : undefined;
  // Kept while the sheet plays its exit.
  const lastDetails = useRef(detailsOffer);
  if (detailsOffer) lastDetails.current = detailsOffer;
  const sheetOffer = detailsOffer ?? lastDetails.current;
  // While files are dragged over another page, the sidebar shows where a drop will land.
  const dropLandsOnTransfer = dropHover === null && nav !== "send";

  return (
    <RequestCenterContext.Provider value={requests}>
    <div className="lt-app">
      <aside className="lt-sidebar">
        {/* macOS: the traffic lights sit here; the gap doubles as a window drag handle. */}
        <div className="lt-titlebar-gap" data-tauri-drag-region />

        <div className="lt-brand" data-tauri-drag-region>
          <Logo size={28} />
          <div className="min-w-0">
            <div className="lt-brand-name lt-truncate">{t.appName}</div>
            <div className="lt-brand-sub lt-truncate">{state.config.device_name}</div>
          </div>
        </div>

        <nav className="lt-nav" aria-label={t.navLabel}>
          {navItems.map(({ key, label, icon: Icon }, i) => (
            <button
              key={key}
              type="button"
              className="lt-nav-item"
              aria-current={nav === key ? "page" : undefined}
              aria-keyshortcuts={`${isMac() ? "Meta" : "Control"}+${i + 1}`}
              aria-label={
                key === "activity" && pendingCount > 0
                  ? plural(locale, t.navActivityRequests, pendingCount)
                  : undefined
              }
              data-drop={(key === "send" && dropLandsOnTransfer) || undefined}
              data-badged={(key === "activity" && pendingCount > 0) || undefined}
              onClick={() => setNav(key)}
            >
              <Icon strokeWidth={1.75} aria-hidden />
              <span className="lt-nav-label">{label}</span>
              {key === "activity" && (
                <CountBadge
                  count={pendingCount}
                  label={plural(locale, t.navActivityRequests, pendingCount)}
                />
              )}
              <span className="lt-kbd" aria-hidden>
                {shortcut(String(i + 1))}
              </span>
            </button>
          ))}
        </nav>

        <div className="lt-sidebar-foot">
          {state.pending_update_version && (
            <button type="button" className="lt-link" onClick={() => openSettings("updates")}>
              <CircleArrowUp strokeWidth={1.75} aria-hidden />
              {fmt(t.updateReady, { v: state.pending_update_version })}
            </button>
          )}
          <div>
            <StatusDot tone={onlineCount > 0 ? "ok" : "off"} />
            {devices.length === 0
              ? t.sidebarNoDevices
              : plural(locale, t.sidebarDevicesOnline, onlineCount)}
          </div>
          <div className="lt-mono">v{state.app_version}</div>
        </div>
      </aside>

      <main className="lt-content">
        {pasteProblem && (
          <NoticeBar tone="danger" dismissLabel={t.close} onDismiss={() => setPasteProblem(null)}>
            <ErrorText t={t} problem={pasteProblem} />
          </NoticeBar>
        )}
        {data.loadProblem && (
          <NoticeBar tone="danger" action={t.tryAgain} onAction={data.reload}>
            {t.loadFailed} <ErrorText t={t} problem={data.loadProblem} />
          </NoticeBar>
        )}
        <StartupNotices
          t={t}
          notices={notices}
          onDismiss={dismissNotice}
          onOpenSettings={openSettings}
          config={state.config}
          onConfigSaved={data.configSaved}
          bridge={data.bridge}
        />

        <RequestBar
          t={t}
          locale={locale}
          platform={state.platform}
          incoming={data.incoming}
          transfers={data.transfers}
          devices={devices}
          contacts={data.contacts}
          downloadDir={state.config.download_dir}
          autoAcceptMaxBytes={state.config.receive.auto_accept_max_bytes}
          center={requests}
          onShowActivity={() => go("activity")}
          onChangeFolder={() => openSettings("files", "set-download-dir")}
        />
        {sheetOffer && (
          <RequestDetailsSheet
            open={detailsOffer !== undefined}
            t={t}
            locale={locale}
            offer={sheetOffer}
            {...requestSender(sheetOffer, devices, data.contacts)}
            instant={requests.details?.instant ?? true}
            downloadDir={state.config.download_dir}
            autoAcceptMaxBytes={state.config.receive.auto_accept_max_bytes}
            center={requests}
            onClose={requests.closeDetails}
            onChangeFolder={() => {
              requests.closeDetails();
              openSettings("files", "set-download-dir");
            }}
          />
        )}

        {nav === "send" && (
          <SendPage
            locale={locale}
            session={session}
            downloadDir={state.config.download_dir}
            platform={state.platform}
            devices={devices}
            presence={presence}
            contacts={data.contacts}
            contactPresence={data.contactPresence}
            outgoing={data.outgoing}
            requests={requests}
            transfers={data.transfers}
            onShowPeer={showTarget}
            onInvitePerson={invitePerson}
            cloudConfigured={defaultStorage(state.config.storage) !== null}
            dropHover={dropHover}
            onAddDevice={() => addDevice()}
            onAddDeviceCode={addDevice}
            onCloudSetup={() => openSettings("storage")}
          />
        )}
        {nav === "activity" && (
          <ActivityPage
            locale={locale}
            platform={state.platform}
            shares={data.shares}
            transfers={data.transfers}
            incoming={data.incoming}
            outgoing={data.outgoing}
            slowRelay={data.slowRelay}
            devices={devices}
            onSendAgain={sendAgain}
            session={session}
            highlight={activityHighlight}
            onShareStopped={data.refreshShares}
            onSharesRemoved={data.sharesRemoved}
            onTransfersRemoved={data.transfersRemoved}
            onOpenSettings={openSettingsFor}
            onAddDevice={() => addDevice()}
            onReceiveLink={(link) => {
              session.offerLink(link);
              go("send");
            }}
            onSendFiles={async () => {
              const picked = await pickPaths(false).catch(() => []);
              if (picked.length === 0) return;
              session.addItems(picked);
              session.setTab("send");
              go("send");
            }}
          />
        )}
        {nav === "clipboard" && <ClipboardPage locale={locale} data={data} />}
        {nav === "devices" && (
          <DevicesPage
            locale={locale}
            state={state}
            data={data}
            people={people}
            session={session}
            view={devicesView}
            onViewChange={changeDevicesView}
            dropHover={dropHover}
            onOpenSettings={openSettings}
          />
        )}
        {nav === "settings" && (
          <SettingsPage
            locale={locale}
            state={state}
            category={settingsCategory}
            onCategoryChange={setSettingsCategory}
            onConfigSaved={data.configSaved}
            onStorageSaved={data.storageSaved}
          />
        )}
      </main>

      <PeopleSheets
        t={t}
        locale={locale}
        view={devicesView}
        onViewChange={changeDevicesView}
        data={data}
        people={people}
        onShow={showPeer}
        onOpenShareLink={(link) => {
          session.offerLink(link);
          go("send");
        }}
        onOpenBridgeSettings={() => openSettings("advanced")}
      />
    </div>
    </RequestCenterContext.Provider>
  );
}
