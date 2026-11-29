import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./index.css";

// Decide the platform skin before first paint so the window never flashes the wrong metrics.
// Anything that is not macOS (Windows, and Linux in development) gets the Windows 11 skin.
document.documentElement.dataset.platform = /Mac/i.test(navigator.userAgent) ? "macos" : "windows";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
