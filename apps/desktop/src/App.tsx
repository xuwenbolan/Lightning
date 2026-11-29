import { useEffect, useLayoutEffect, useState } from "react";
import { Loader2 } from "lucide-react";
import { Announcer } from "@/components/Announcer";
import { ErrorBoundary } from "@/components/ErrorBoundary";
import {
  applyTheme,
  readLaunchHints,
  rememberLaunchHints,
  resolveMaterial,
} from "@/lib/appearance";
import { dictionaries, resolveLocale } from "@/lib/i18n";
import type { AppBootstrapState } from "@/lib/tauri";
import { MainWindow } from "@/MainWindow";
import { Onboarding } from "@/pages/Onboarding";
import { QuickPopup } from "@/pages/QuickPopup";
import { QuickSend } from "@/pages/QuickSend";
import { useCoreData } from "@/state/core-data";

type View = "main" | "quick-popup" | "quick-send";

function currentView(): View {
  const view = new URLSearchParams(window.location.search).get("view");
  return view === "quick-popup" || view === "quick-send" ? view : "main";
}

/** One webview per window; the `view` query parameter says which window this one is. */
export function App() {
  return (
    <ErrorBoundary>
      <Announcer />
      <Window />
    </ErrorBoundary>
  );
}
export default App;

function Window() {
  const [view] = useState(currentView);
  const data = useCoreData();
  const { state } = data;
  useAppearance(state);

  if (!state) {
    return (
      <LaunchShell popup={view !== "main"} label={dictionaries[resolveLocale("auto")].loading} />
    );
  }
  const locale = resolveLocale(state.config.locale);
  if (view === "quick-popup") return <QuickPopup locale={locale} data={data} />;
  if (view === "quick-send") return <QuickSend locale={locale} state={state} data={data} />;
  if (!state.config.onboarding_completed) {
    return <Onboarding config={state.config} onDone={data.configSaved} />;
  }
  return <MainWindow locale={locale} state={state} data={data} />;
}

/** Keep <html> in step with the settings: theme class, window material, language. */
function useAppearance(state: AppBootstrapState | null) {
  // "system" tracks the OS appearance live, so switching macOS / Windows to dark flips the app
  // too. A layout effect, so the frame that first shows the content is already in the right
  // theme.
  const theme = state?.config.theme;
  const onboarded = state?.config.onboarding_completed;
  useLayoutEffect(() => {
    if (theme === undefined) return;
    const root = document.documentElement;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const apply = () => applyTheme(root, theme, media.matches);
    apply();
    media.addEventListener("change", apply);
    return () => media.removeEventListener("change", apply);
  }, [theme]);
  // Whether the native window material is really behind the webview, which is not always what
  // the setting asks for. Kept apart from the theme: a missing report must not hold it back.
  const loaded = state !== null;
  const material = state?.material;
  useLayoutEffect(() => {
    if (loaded) document.documentElement.dataset.material = resolveMaterial(material);
  }, [loaded, material]);
  // What the next launch needs before its first frame (see lib/appearance.ts).
  useEffect(() => {
    if (theme !== undefined) rememberLaunchHints({ theme, onboarded: onboarded === true });
  }, [theme, onboarded]);
  // Assistive technology reads the page in the language of the UI, not of the HTML file.
  const localeSetting = state?.config.locale;
  useLayoutEffect(() => {
    if (localeSetting !== undefined) document.documentElement.lang = resolveLocale(localeSetting);
  }, [localeSetting]);
}

/**
 * A window before the bootstrap state arrives: its empty frame, already in the right theme, the
 * way a native window appears before its content. It paints itself opaque, because the native
 * material may not be in place yet. "Loading" is spelled out only when the core is slow to start.
 */
function LaunchShell({ popup, label }: { popup: boolean; label: string }) {
  // Only the main window has a sidebar, and only after onboarding.
  const [onboarded] = useState(() => readLaunchHints()?.onboarded === true);
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    const id = window.setTimeout(() => setSlow(true), 600);
    return () => window.clearTimeout(id);
  }, []);

  const progress = (
    <div className="lt-launch" role="status">
      {slow && (
        <>
          <Loader2 className="lt-spin" strokeWidth={1.75} />
          {label}
        </>
      )}
    </div>
  );
  if (popup) {
    return (
      <div className="lt-app lt-popup" aria-busy="true">
        {progress}
      </div>
    );
  }
  if (!onboarded) {
    return (
      <div className="lt-onboard" aria-busy="true">
        <div className="lt-onboard-drag" data-tauri-drag-region />
        {progress}
      </div>
    );
  }
  return (
    <div className="lt-app" aria-busy="true">
      <aside className="lt-sidebar">
        <div className="lt-titlebar-gap" data-tauri-drag-region />
      </aside>
      <main className="lt-content">{progress}</main>
    </div>
  );
}
