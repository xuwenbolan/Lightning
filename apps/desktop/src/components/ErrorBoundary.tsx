import { Component, type ErrorInfo, type ReactNode } from "react";
import { dictionaries, resolveLocale } from "@/lib/i18n";

/**
 * Last line of defence: a render error would otherwise unmount the whole tree and leave an
 * empty (transparent) window with no way back. Shows the error and a way to start over.
 */
export class ErrorBoundary extends Component<{ children: ReactNode }, { error: Error | null }> {
  state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("Lightning UI crashed", error, info.componentStack);
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    // The settings may be what broke: use the system language, like the launch frame.
    const t = dictionaries[resolveLocale("auto")];
    return (
      <div className="lt-crash" role="alert">
        <div className="lt-empty-title">{t.crashTitle}</div>
        <p className="lt-secondary">{t.crashBody}</p>
        <p className="lt-status-detail" lang="en">
          {error.message}
        </p>
        <button type="button" className="lt-btn lt-btn-primary" onClick={() => location.reload()}>
          {t.crashReload}
        </button>
      </div>
    );
  }
}
