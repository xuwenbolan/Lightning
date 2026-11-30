// Events from the shell and the core.
import type { UnlistenFn } from "@tauri-apps/api/event";
import { on } from "./runtime.ts";
import type { AppEvent, NavigateRequest, UpdateStatus, WindowLabel } from "./types.ts";

export const eventsApi = {
  onCoreEvent(cb: (payload: AppEvent) => void): Promise<UnlistenFn> {
    return on<AppEvent>("lightning://event", cb);
  },
  /**
   * Wake-up signal: paths are waiting. The payload is the queue at that moment, but events sent
   * before the webview listened are lost, so collect with `takeQuickSendPaths` instead.
   */
  onQuickSendPaths(cb: (queue: string[]) => void): Promise<UnlistenFn> {
    return on<string[]>("lightning://quick-send-paths", cb);
  },
  /**
   * The saved config or the native state derived from it changed; refetch `getAppState`. The
   * payload is null: the config is not broadcast.
   */
  onConfigChanged(cb: (payload: null) => void): Promise<UnlistenFn> {
    return on<null>("lightning://config-changed", cb);
  },
  /** `skipped` core events were dropped; refetch everything they normally keep fresh. */
  onResync(cb: (payload: { skipped: number }) => void): Promise<UnlistenFn> {
    return on<{ skipped: number }>("lightning://resync", cb);
  },
  /** Rust showed and focused a window. Arrives in every window: compare the label. */
  onWindowShown(cb: (label: WindowLabel) => void): Promise<UnlistenFn> {
    return on<{ label: WindowLabel }>("lightning://window-shown", (p) => cb(p.label));
  },
  /** Rust hid a window. Arrives in every window: compare the label. */
  onWindowHidden(cb: (label: WindowLabel) => void): Promise<UnlistenFn> {
    return on<{ label: WindowLabel }>("lightning://window-hidden", (p) => cb(p.label));
  },
  /** The whole updater state, on every change (download progress about 4 times a second). */
  onUpdateStatus(cb: (status: UpdateStatus) => void): Promise<UnlistenFn> {
    return on<UpdateStatus>("lightning://update-status", cb);
  },
  /** A notification was clicked. Arrives in every window: compare the label. */
  onNavigate(cb: (request: NavigateRequest) => void): Promise<UnlistenFn> {
    return on<NavigateRequest>("lightning://navigate", cb);
  },
  /** The trusted devices changed (in any window, or a phone / desktop paired); refetch them. */
  onDevicesChanged(cb: (payload: null) => void): Promise<UnlistenFn> {
    return on<null>("lightning://devices-changed", cb);
  },
  /** Clipboard entries were pinned, unpinned or deleted (in any window); refetch the history. */
  onClipboardChanged(cb: (payload: null) => void): Promise<UnlistenFn> {
    return on<null>("lightning://clipboard-changed", cb);
  },
};
