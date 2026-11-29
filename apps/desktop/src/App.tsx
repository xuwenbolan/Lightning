import { useCallback, useEffect, useState } from "react";
import { ArrowUpDown, Clipboard, History, MonitorSmartphone, Settings } from "lucide-react";
import {
  api,
  type AppBootstrapState,
  type ClipboardItem,
  type DevicePresence,
  type ShareRecord,
  type TransferProgressEvent,
  type TrustedDevice,
} from "@/lib/tauri";
import { dictionaries, resolveLocale } from "@/lib/i18n";
import { Onboarding } from "@/pages/Onboarding";
import { SendPage } from "@/pages/SendPage";
import { ActivityPage } from "@/pages/ActivityPage";
import { ClipboardPage } from "@/pages/ClipboardPage";
import { DevicesPage } from "@/pages/DevicesPage";
import { SettingsPage } from "@/pages/SettingsPage";
import { QuickPopup } from "@/pages/QuickPopup";
import { QuickSend } from "@/pages/QuickSend";
import { StatusDot } from "@/components/ui/primitives";
import { Logo } from "@/components/Logo";
import { isMac, isMod, shortcut } from "@/lib/utils";

export type NavKey = "send" | "activity" | "clipboard" | "devices" | "settings";

export function App() {
  const [state, setState] = useState<AppBootstrapState | null>(null);
  const [nav, setNav] = useState<NavKey>("send");
  // Devices page opens straight into "add a device" when reached from the Send page.
  const [devicesIntent, setDevicesIntent] = useState<"add" | null>(null);
  const [shares, setShares] = useState<ShareRecord[]>([]);
  const [transfers, setTransfers] = useState<TransferProgressEvent[]>([]);
  const [clipboard, setClipboard] = useState<ClipboardItem[]>([]);
  const [devices, setDevices] = useState<TrustedDevice[]>([]);
  const [presence, setPresence] = useState<Record<string, DevicePresence>>({});

  const view =
    typeof window !== "undefined" ? new URLSearchParams(window.location.search).get("view") : null;

  const applyPresence = useCallback((list: DevicePresence[]) => {
    setPresence(Object.fromEntries(list.map((p) => [p.device_id, p])));
  }, []);

  const refreshAll = useCallback(async () => {
    const [s, tr, cb, dev] = await Promise.all([
      api.listShares(),
      api.listTransfers(),
      api.listClipboard(),
      api.listDevices(),
    ]);
    setShares(s);
    setTransfers(tr);
    setClipboard(cb);
    setDevices(dev);
  }, []);

  useEffect(() => {
    api.getAppState().then((s) => {
      setState(s);
      refreshAll();
      api.listDevicePresence().then(applyPresence);
      // The first background ping runs at startup; ask again so the UI does not wait 30 s.
      api.refreshDevicePresence().then(applyPresence);
    });
    let unlisten: (() => void) | undefined;
    api
      .onCoreEvent((ev) => {
        if (ev.event === "device_presence") applyPresence(ev.devices);
        else refreshAll();
      })
      .then((fn) => {
        unlisten = fn;
      });
    return () => unlisten?.();
  }, [refreshAll, applyPresence]);

  // Apply system / light / dark theme class, and whether the native window material is in use.
  // "system" tracks the OS appearance live, so switching macOS/Windows to dark flips the app too.
  const theme = state?.config.theme;
  const vibrancy = state?.config.native_vibrancy;
  useEffect(() => {
    if (theme === undefined) return;
    const root = document.documentElement;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const apply = () =>
      root.classList.toggle("dark", theme === "dark" || (theme === "system" && media.matches));
    apply();
    root.dataset.material = vibrancy ? "native" : "solid";
    media.addEventListener("change", apply);
    return () => media.removeEventListener("change", apply);
  }, [theme, vibrancy]);

  // ⌘1…⌘5 switch sections; holding ⌘ reveals the shortcut hints in the sidebar.
  useEffect(() => {
    const order: NavKey[] = ["send", "activity", "clipboard", "devices", "settings"];
    const root = document.documentElement;
    const setMod = (on: boolean) => (root.dataset.mod = on ? "true" : "false");
    function onKeyDown(e: KeyboardEvent) {
      setMod(isMod(e) && !e.shiftKey && !e.altKey);
      if (!isMod(e) || e.shiftKey || e.altKey) return;
      const idx = Number(e.key) - 1;
      if (idx >= 0 && idx < order.length) {
        e.preventDefault();
        setNav(order[idx]);
      } else if (e.key === ",") {
        // ⌘, is the platform-wide shortcut for Settings.
        e.preventDefault();
        setNav("settings");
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
  }, []);

  if (!state) {
    return (
      <div className="lt-onboard" style={{ alignItems: "center", justifyContent: "center" }}>
        {dictionaries[resolveLocale("auto")].loading}
      </div>
    );
  }

  const locale = resolveLocale(state.config.locale);
  const t = dictionaries[locale];

  if (view === "quick-popup") {
    return <QuickPopup locale={locale} clipboard={clipboard} onRefresh={refreshAll} />;
  }
  if (view === "quick-send") {
    return <QuickSend locale={locale} devices={devices} presence={presence} />;
  }
  if (!state.config.onboarding_completed) {
    return (
      <Onboarding config={state.config} onDone={(cfg) => setState({ ...state, config: cfg })} />
    );
  }

  const navItems: { key: NavKey; label: string; icon: typeof Settings }[] = [
    { key: "send", label: t.navSend, icon: ArrowUpDown },
    { key: "activity", label: t.navActivity, icon: History },
    { key: "clipboard", label: t.navClipboard, icon: Clipboard },
    { key: "devices", label: t.navDevices, icon: MonitorSmartphone },
    { key: "settings", label: t.navSettings, icon: Settings },
  ];
  const onlineCount = devices.filter((d) => presence[d.id]?.online).length;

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

        <nav className="lt-nav">
          {navItems.map(({ key, label, icon: Icon }, i) => (
            <button
              key={key}
              className="lt-nav-item"
              aria-current={nav === key ? "page" : undefined}
              aria-keyshortcuts={`${isMac() ? "Meta" : "Control"}+${i + 1}`}
              onClick={() => setNav(key)}
            >
              <Icon strokeWidth={1.75} />
              <span>{label}</span>
              <span className="lt-kbd" aria-hidden>
                {shortcut(String(i + 1))}
              </span>
            </button>
          ))}
        </nav>

        <div className="lt-sidebar-foot">
          {state.pending_update_version && (
            <button
              type="button"
              className="lt-link"
              style={{ marginLeft: -6 }}
              onClick={() => setNav("settings")}
            >
              {t.updateReady.replace("{v}", state.pending_update_version)}
            </button>
          )}
          <div>
            <StatusDot tone={onlineCount > 0 ? "ok" : "off"} />
            {devices.length === 0
              ? t.sidebarNoDevices
              : t.sidebarDevicesOnline.replace("{n}", String(onlineCount))}
          </div>
          <div className="lt-mono" style={{ color: "var(--label-3)" }}>
            v{state.app_version}
          </div>
        </div>
      </aside>

      <main className="lt-content">
        {nav === "send" && (
          <SendPage
            locale={locale}
            downloadDir={state.config.download_dir}
            devices={devices}
            presence={presence}
            onShareCreated={refreshAll}
            onAddDevice={() => {
              setDevicesIntent("add");
              setNav("devices");
            }}
          />
        )}
        {nav === "activity" && (
          <ActivityPage
            locale={locale}
            shares={shares}
            transfers={transfers}
            onRefresh={refreshAll}
          />
        )}
        {nav === "clipboard" && (
          <ClipboardPage locale={locale} items={clipboard} onRefresh={refreshAll} />
        )}
        {nav === "devices" && (
          <DevicesPage
            locale={locale}
            deviceName={state.config.device_name}
            platform={state.platform}
            bridgePort={state.bridge_port}
            devices={devices}
            presence={presence}
            intent={devicesIntent}
            onIntentHandled={() => setDevicesIntent(null)}
            onRefresh={async () => {
              await refreshAll();
              applyPresence(await api.refreshDevicePresence());
            }}
          />
        )}
        {nav === "settings" && (
          <SettingsPage
            locale={locale}
            platform={state.platform}
            appVersion={state.app_version}
            nodeId={state.node_id}
            pendingUpdateVersion={state.pending_update_version}
            config={state.config}
            onConfigSaved={(cfg) => setState({ ...state, config: cfg })}
          />
        )}
      </main>
    </div>
  );
}
export default App;
