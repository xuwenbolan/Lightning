import { useCallback, useEffect, useRef, useState } from "react";
import {
  ArrowUpDown,
  CircleArrowUp,
  Clipboard,
  History,
  MonitorSmartphone,
  Settings,
} from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { Logo } from "@/components/Logo";
import { NoticeBar } from "@/components/NoticeBar";
import { StatusDot } from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { useFileDrop, useLatest, useTauriEvent } from "@/lib/hooks";
import { dictionaries, fmt, plural, type SupportedLocale } from "@/lib/i18n";
import { extractPairingCode, extractShareLink } from "@/lib/links";
import { canReceiveNow, isPhone } from "@/lib/present";
import { api, type AppBootstrapState, type StartupNotice } from "@/lib/tauri";
import { isMac, isMod, shortcut } from "@/lib/utils";
import { ActivityPage } from "@/pages/ActivityPage";
import { ClipboardPage } from "@/pages/ClipboardPage";
import {
  DevicesPage,
  devicesViewAfter,
  INITIAL_DEVICES_VIEW,
  type DevicesView,
} from "@/pages/DevicesPage";
import { SendPage } from "@/pages/SendPage";
import { SettingsPage, type SettingsCategory } from "@/pages/SettingsPage";
import type { CoreData } from "@/state/core-data";
import { useTransferSession } from "@/state/transfer";

export type NavKey = "send" | "activity" | "clipboard" | "devices" | "settings";

const NAV_ORDER: NavKey[] = ["send", "activity", "clipboard", "devices", "settings"];

/** The main window after onboarding: sidebar, the five pages, and what lives above them. */
export function MainWindow({
  locale,
  state,
  data,
}: {
  locale: SupportedLocale;
  state: AppBootstrapState;
  data: CoreData;
}) {
  const t = dictionaries[locale];
  const { devices, presence } = data;
  const [nav, setNav] = useState<NavKey>("send");
  // Page state that has to survive a visit to another page lives here: the transfer in
  // progress, the device being paired, the settings category a link points at.
  const session = useTransferSession(data.shareChanged);
  const [devicesView, setDevicesView] = useState<DevicesView>(INITIAL_DEVICES_VIEW);
  const [settingsCategory, setSettingsCategory] = useState<SettingsCategory>("general");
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

  const addDevice = useCallback(
    (code = "") => {
      setDevicesView((view) => ({ ...view, selection: { kind: "add" }, pendingCode: code }));
      go("devices");
    },
    [go],
  );
  const openSettings = useCallback(
    (category: SettingsCategory) => {
      setSettingsCategory(category);
      go("settings");
    },
    [go],
  );

  // A clicked "files received" notification shows this window and asks for Activity.
  useTauriEvent(api.onNavigate, (request) => {
    if (request.label === "main") go(request.page);
  });

  // ⌘1…⌘5 switch sections; holding ⌘ reveals the shortcut hints in the sidebar.
  useEffect(() => {
    const root = document.documentElement;
    const setMod = (on: boolean) => (root.dataset.mod = on ? "true" : "false");
    function onKeyDown(e: KeyboardEvent) {
      setMod(isMod(e) && !e.shiftKey && !e.altKey);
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
  }, [go]);

  // An invite or a pairing code on screen ended (used, expired): the Devices page shows the
  // device it added, whichever page is showing now.
  const devicesNow = useLatest(devicesView);
  useTauriEvent(api.onCoreEvent, (ev) => {
    const ended = devicesViewAfter(devicesNow.current, ev, t);
    if (!ended) return;
    if (ended.message) announce(ended.message);
    if (ended.added) data.deviceChanged(ended.added);
    const added = ended.added;
    setDevicesView((view) => ({
      ...view,
      ...ended.patch,
      ...(added ? { selection: { kind: "device", id: added.id } } : {}),
    }));
  });

  // A share link or an invite pasted anywhere outside a text field goes where it belongs,
  // whichever page is showing. Text around it ("here you go: lightning://…") does not matter.
  const routes = useLatest({ session, addDevice, go });
  useEffect(() => {
    function onPaste(e: ClipboardEvent) {
      const target = e.target instanceof Element ? e.target : null;
      if (target?.closest("input, textarea, [contenteditable]")) return;
      const text = e.clipboardData?.getData("text") ?? "";
      const link = extractShareLink(text);
      const code = link ? null : extractPairingCode(text);
      if (link) {
        e.preventDefault();
        routes.current.session.offerLink(link);
        routes.current.go("send");
      } else if (code) {
        e.preventDefault();
        routes.current.addDevice(code);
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
      if (device && canReceiveNow(device, presence[device.id])) {
        // A phone's queue is on its Devices page; anything else reports on its Transfer tile.
        if (!(nav === "devices" && isPhone(device))) {
          session.setTab("send");
          go("send");
        }
        void session.sendTo(device, paths);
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
    { key: "devices", label: t.navDevices, icon: MonitorSmartphone },
    { key: "settings", label: t.navSettings, icon: Settings },
  ];
  const onlineCount = devices.filter((d) => presence[d.id]?.online).length;
  // While files are dragged over another page, the sidebar shows where a drop will land.
  const dropLandsOnTransfer = dropHover === null && nav !== "send";

  return (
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
              data-drop={(key === "send" && dropLandsOnTransfer) || undefined}
              onClick={() => setNav(key)}
            >
              <Icon strokeWidth={1.75} aria-hidden />
              <span>{label}</span>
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
        {data.loadProblem && (
          <NoticeBar tone="danger" action={t.tryAgain} onAction={data.reload}>
            {t.loadFailed} <ErrorText t={t} problem={data.loadProblem} />
          </NoticeBar>
        )}
        {notices.map((notice) =>
          notice.kind === "blob_store_reset" ||
          notice.kind === "identity_reset" ||
          notice.kind === "state_db_recovered" ? (
            <NoticeBar
              key={notice.kind}
              dismissLabel={t.close}
              onDismiss={() => dismissNotice(notice)}
            >
              {notice.kind === "blob_store_reset"
                ? t.noticeBlobStoreReset
                : notice.kind === "identity_reset"
                  ? t.noticeIdentityReset
                  : t.noticeStateDbRecovered}{" "}
              {t.noticeConfigBackup}{" "}
              <span className="lt-mono lt-selectable">{notice.backup_path}</span>
            </NoticeBar>
          ) : notice.kind === "relay_url_ignored" ? (
            <NoticeBar
              key={notice.kind}
              action={t.noticeOpenSettings}
              onAction={() => {
                dismissNotice(notice);
                openSettings("advanced");
              }}
              dismissLabel={t.close}
              onDismiss={() => dismissNotice(notice)}
            >
              {t.noticeRelayIgnored}
            </NoticeBar>
          ) : notice.kind === "ios_profile_outdated" ? (
            <NoticeBar
              key={notice.kind}
              dismissLabel={t.close}
              onDismiss={() => dismissNotice(notice)}
            >
              {t.noticeIosProfileOutdated}
            </NoticeBar>
          ) : (
            <NoticeBar
              key={notice.kind}
              dismissLabel={t.close}
              onDismiss={() => dismissNotice(notice)}
            >
              {notice.full_reset ? t.noticeConfigReset : t.noticeConfigRepaired}
              {notice.backup_path && (
                <>
                  {" "}
                  {t.noticeConfigBackup}{" "}
                  <span className="lt-mono lt-selectable">{notice.backup_path}</span>
                </>
              )}
            </NoticeBar>
          ),
        )}

        {nav === "send" && (
          <SendPage
            locale={locale}
            session={session}
            downloadDir={state.config.download_dir}
            platform={state.platform}
            devices={devices}
            presence={presence}
            transfers={data.transfers}
            openlistConfigured={state.config.openlist.endpoint_url.trim() !== ""}
            dropHover={dropHover}
            onAddDevice={() => addDevice()}
            onAddDeviceCode={addDevice}
            onOpenListSetup={() => openSettings("openlist")}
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
            onShareStopped={data.refreshShares}
            onSharesRemoved={data.sharesRemoved}
            onTransfersRemoved={data.transfersRemoved}
          />
        )}
        {nav === "clipboard" && <ClipboardPage locale={locale} data={data} />}
        {nav === "devices" && (
          <DevicesPage
            locale={locale}
            state={state}
            data={data}
            view={devicesView}
            onViewChange={(patch) => setDevicesView((view) => ({ ...view, ...patch }))}
            dropHover={dropHover}
            onOpenShareLink={(link) => {
              session.offerLink(link);
              go("send");
            }}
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
          />
        )}
      </main>
    </div>
  );
}
