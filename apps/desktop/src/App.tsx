import { useCallback, useEffect, useState } from "react";
import {
  Activity,
  ClipboardList,
  Send,
  Settings,
  Smartphone,
  Zap,
} from "lucide-react";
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

type NavKey = "send" | "activity" | "clipboard" | "devices" | "settings";

export function App() {
  const [state, setState] = useState<AppBootstrapState | null>(null);
  const [nav, setNav] = useState<NavKey>("send");
  const [shares, setShares] = useState<ShareRecord[]>([]);
  const [transfers, setTransfers] = useState<TransferProgressEvent[]>([]);
  const [clipboard, setClipboard] = useState<ClipboardItem[]>([]);
  const [devices, setDevices] = useState<TrustedDevice[]>([]);

  const view =
    typeof window !== "undefined"
      ? new URLSearchParams(window.location.search).get("view")
      : null;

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
    api.onCoreEvent(() => {
      refreshAll();
    }).then((fn) => {
      unlisten = fn;
    });
    return () => unlisten?.();
  }, [refreshAll]);

  // Apply system / light / dark theme class
  useEffect(() => {
    if (!state) return;
    const root = document.documentElement;
    const prefersDark = window.matchMedia("(prefers-color-scheme: dark)").matches;
    const dark = state.config.theme === "dark" || (state.config.theme === "system" && prefersDark);
    root.classList.toggle("dark", dark);
  }, [state]);

  if (!state) {
    return <div className="native-shell flex h-screen items-center justify-center text-xs">Loading…</div>;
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
      <Onboarding
        config={state.config}
        onDone={(cfg) => setState({ ...state, config: cfg })}
      />
    );
  }

  const navItems: { key: NavKey; label: string; icon: typeof Send }[] = [
    { key: "send", label: t.navSend, icon: Send },
    { key: "activity", label: t.navActivity, icon: Activity },
    { key: "clipboard", label: t.navClipboard, icon: ClipboardList },
    { key: "devices", label: t.navDevices, icon: Smartphone },
    { key: "settings", label: t.navSettings, icon: Settings },
  ];

  return (
    <div className="native-shell flex h-screen overflow-hidden">
      {/* Native-inspired Sidebar */}
      <aside className="flex w-56 shrink-0 flex-col justify-between border-r border-border/60 p-3">
        <div className="space-y-4">
          <div className="flex items-center gap-2.5 px-2 pt-1">
            <div className="flex h-8 w-8 items-center justify-center rounded-xl bg-primary text-primary-foreground shadow-sm">
              <Zap className="h-4 w-4" />
            </div>
            <div className="min-w-0">
              <div className="truncate text-sm font-semibold">{t.appName}</div>
              <div className="truncate text-[11px] text-muted-foreground">
                {state.config.device_name}
              </div>
            </div>
          </div>

          <nav className="space-y-1">
            {navItems.map(({ key, label, icon: Icon }) => (
              <button
                key={key}
                onClick={() => setNav(key)}
                className={`flex w-full items-center gap-2.5 rounded-lg px-3 py-2 text-sm font-medium transition-colors ${
                  nav === key
                    ? "bg-primary/15 text-primary"
                    : "text-muted-foreground hover:bg-accent/60 hover:text-foreground"
                }`}
              >
                <Icon className="h-4 w-4" />
                <span>{label}</span>
              </button>
            ))}
          </nav>
        </div>

        <div className="space-y-1.5 px-2 text-[11px] text-muted-foreground">
          {state.pending_update_version && (
            <Badge variant="default" className="w-full justify-center">
              Update v{state.pending_update_version} ready
            </Badge>
          )}
          <div className="flex items-center justify-between">
            <span>v{state.app_version}</span>
            <span>iroh QUIC</span>
          </div>
        </div>
      </aside>

      {/* Main Content */}
      <main className="flex-1 overflow-y-auto p-6">
        {nav === "send" && (
          <SendPage
            locale={locale}
            onShareCreated={() => {
              refreshAll();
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
      </main>
    </div>
  );
}
export default App;
