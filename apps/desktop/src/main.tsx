import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { applyTheme, readLaunchHints } from "./lib/appearance";
import { resolveLocale } from "./lib/i18n";
import "./index.css";

const root = document.documentElement;

// Decide the platform skin before first paint so the window never flashes the wrong metrics.
// Anything that is not macOS (Windows, and Linux in development) gets the Windows 11 skin.
root.dataset.platform = /Mac/i.test(navigator.userAgent) ? "macos" : "windows";

// The theme and language settings arrive with the async bootstrap. Start from the theme of the
// last run (the OS appearance on a first run) and the system language, so the first frame is
// already right; App corrects both once the settings are known.
applyTheme(
  root,
  readLaunchHints()?.theme ?? "system",
  window.matchMedia("(prefers-color-scheme: dark)").matches,
);
root.lang = resolveLocale("auto");

// A promise nobody handled is a bug in this code, not something the user can act on: keep it
// from vanishing, so it shows in the web inspector and in a bug report's console log.
window.addEventListener("unhandledrejection", (event) => {
  console.error("Unhandled rejection", event.reason);
});

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
