import { useCallback, useEffect, useState } from "react";
import { ArrowUpDown, Clipboard, History, MonitorSmartphone, Settings } from "lucide-react";
import {
  api,
  type AppBootstrapState,
  type ClipboardItem,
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
import { Badge } from "@/components/ui/primitives";
import { Logo } from "@/components/Logo";

type NavKey = "send" | "activity" | "clipboard" | "devices" | "settings";

export function App() {
  const [state, setState] = useState<AppBootstrapState | null>(null);
  const [nav, setNav] = useState<NavKey>("send");
  const [shares, setShares] = useState<ShareRecord[]>([]);
  const [transfers, setTransfers] = useState<TransferProgressEvent[]>([]);
  const [clipboard, setClipboard] = useState<ClipboardItem[]>([]);
  const [devices, setDevices] = useState<TrustedDevice[]>([]);

  const view =
    typeof window !== "undefined" ? new URLSearchParams(window.location.search).get("view") : null;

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
    });
    let unlisten: (() => void) | undefined;
    api
      .onCoreEvent(() => {
        refreshAll();
      })
      .then((fn) => {
        unlisten = fn;
      });
    return () => unlisten?.();
  }, [refreshAll]);

  // Apply system / light / dark theme class, and whether the native window material is in use.
  useEffect(() => {
    if (!state) return;
    const root = document.documentElement;
    const prefersDark = window.matchMedia("(prefers-color-scheme: dark)").matches;
    const dark = state.config.theme === "dark" || (state.config.theme === "system" && prefersDark);
    root.classList.toggle("dark", dark);
    root.dataset.material = state.config.native_vibrancy ? "native" : "solid";
  }, [state]);

  if (!state) {
    return (
      <div className="native-shell flex h-screen items-center justify-center text-xs">
        {dictionaries[resolveLocale("auto")].loading}
      </div>
    );
  }

  const locale = resolveLocale(state.config.locale);
  const t = dictionaries[locale];

  if (view === "quick-popup") {
    return <QuickPopup locale={locale} clipboard={clipboard} shares={shares} />;
  }
  if (view === "quick-send") {
    return <QuickSend locale={locale} />;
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
          {navItems.map(({ key, label, icon: Icon }) => (
            <button
              key={key}
              className="lt-nav-item"
              aria-current={nav === key ? "page" : undefined}
              onClick={() => setNav(key)}
            >
              <Icon strokeWidth={1.75} />
              <span>{label}</span>
            </button>
          ))}
        </nav>

        {state.pending_update_version && (
          <Badge variant="default" className="mx-1 mt-auto justify-center">
            {t.updateReady.replace("{v}", state.pending_update_version)}
          </Badge>
        )}
      </aside>

      <main className="lt-content">
        {nav === "send" ? (
          <SendPage
            locale={locale}
            downloadDir={state.config.download_dir}
            onShareCreated={() => {
              refreshAll();
            }}
          />
        ) : (
          <>
            {/* Pages not yet moved to the new layout: keep a drag handle above them on macOS. */}
            <div className="lt-toolbar lt-toolbar-legacy" data-tauri-drag-region />
            <div className="lt-scroll lt-scroll-legacy">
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
                  nodeId={state.node_id}
                  bridgePort={state.bridge_port}
                  devices={devices}
                  onRefresh={refreshAll}
                />
              )}
              {nav === "settings" && (
                <SettingsPage
                  locale={locale}
                  platform={state.platform}
                  appVersion={state.app_version}
                  pendingUpdateVersion={state.pending_update_version}
                  config={state.config}
                  onConfigSaved={(cfg) => setState({ ...state, config: cfg })}
                />
              )}
            </div>
          </>
        )}
      </main>
    </div>
  );
}
export default App;
