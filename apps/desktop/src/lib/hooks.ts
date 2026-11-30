import { useCallback, useEffect, useRef, useState } from "react";
import type { UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { announce } from "./announce.ts";
import { copyText } from "./copy.ts";
import type { CopyOptions } from "./copy-core.ts";
import { toProblem, type Problem } from "./errors.ts";
import { isTauri } from "./tauri/index.ts";

/** The latest value of something that changes every render, for a callback that must not. */
export function useLatest<T>(value: T) {
  const ref = useRef(value);
  ref.current = value;
  return ref;
}

/**
 * Listen to a Tauri event for the lifetime of the component. Subscribing is asynchronous; if
 * the component goes away first, the listener is removed as soon as it exists instead of
 * being leaked. `subscribe` must be stable (an `api.on…` function); `handler` may change.
 */
export function useTauriEvent<T>(
  subscribe: (cb: (payload: T) => void) => Promise<UnlistenFn>,
  handler: (payload: T) => void,
): void {
  const latest = useLatest(handler);
  useEffect(() => {
    let cancelled = false;
    let unlisten: UnlistenFn | undefined;
    subscribe((payload) => latest.current(payload)).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [subscribe, latest]);
}

/** Whether the component is still mounted, for the tail of an async action. */
export function useMounted() {
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  return mounted;
}

export interface Action<A extends unknown[]> {
  /** Starts the action unless it is already running. Resolves with whether it succeeded. */
  run: (...args: A) => Promise<boolean>;
  pending: boolean;
  problem: Problem | null;
  clearProblem: () => void;
}

/**
 * An action the user starts and waits for: it cannot be started twice, it says while it is
 * running, and a failure is kept as a `Problem` to show next to the control instead of being
 * dropped.
 */
export function useAction<A extends unknown[]>(action: (...args: A) => Promise<void>): Action<A> {
  const [pending, setPending] = useState(false);
  const [problem, setProblem] = useState<Problem | null>(null);
  const running = useRef(false);
  const mounted = useMounted();
  const latest = useLatest(action);
  const run = useCallback(
    async (...args: A) => {
      if (running.current) return false;
      running.current = true;
      setPending(true);
      setProblem(null);
      try {
        await latest.current(...args);
        return true;
      } catch (error) {
        if (mounted.current) setProblem(toProblem(error));
        return false;
      } finally {
        running.current = false;
        if (mounted.current) setPending(false);
      }
    },
    [latest, mounted],
  );
  const clearProblem = useCallback(() => setProblem(null), []);
  return { run, pending, problem, clearProblem };
}

export type CopyState = "idle" | "copied" | "failed";

/**
 * Copy with feedback: the state flips to "copied" or "failed" for a moment, and the result is
 * announced, because the visible change is often only an icon.
 */
export function useCopy(messages: { copied: string; failed: string }, options: CopyOptions = {}) {
  const [state, setState] = useState<CopyState>("idle");
  const timer = useRef<number | undefined>(undefined);
  const mounted = useMounted();
  const latest = useLatest(messages);
  const latestOptions = useLatest(options);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const copy = useCallback(
    async (text: string) => {
      const ok = await copyText(text, latestOptions.current);
      announce(ok ? latest.current.copied : latest.current.failed, { urgent: !ok });
      if (mounted.current) {
        setState(ok ? "copied" : "failed");
        window.clearTimeout(timer.current);
        // A failure stays longer: it tells the user to do something else.
        timer.current = window.setTimeout(() => setState("idle"), ok ? 1600 : 4000);
      }
      return ok;
    },
    [latest, latestOptions, mounted],
  );
  return { state, copy };
}

export interface FileDrop {
  /** Files are being dragged over the window; `target` is the `data-drop-target` under them. */
  onHover: (target: string | null) => void;
  onLeave: () => void;
  onDrop: (paths: string[], target: string | null) => void;
}

/** The `data-drop-target` value of the element at a drag position, if any. */
function dropTargetAt(position: { x: number; y: number }): string | null {
  // Tauri reports physical pixels; the DOM works in CSS pixels.
  const scale = window.devicePixelRatio || 1;
  const element = document.elementFromPoint(position.x / scale, position.y / scale);
  return element?.closest<HTMLElement>("[data-drop-target]")?.dataset.dropTarget ?? null;
}

/**
 * Native file drops for the whole window. They arrive as a webview event, not as HTML5
 * drag-and-drop, so one subscription per window decides where a drop goes: an element marked
 * `data-drop-target="…"` under the pointer, or the window itself.
 */
export function useFileDrop(handlers: FileDrop): void {
  const latest = useLatest(handlers);
  useEffect(() => {
    if (!isTauri()) return;
    let cancelled = false;
    let unlisten: UnlistenFn | undefined;
    getCurrentWebview()
      .onDragDropEvent(({ payload }) => {
        if (payload.type === "enter" || payload.type === "over") {
          latest.current.onHover(dropTargetAt(payload.position));
        } else if (payload.type === "leave") {
          latest.current.onLeave();
        } else if (payload.type === "drop") {
          latest.current.onLeave();
          if (payload.paths.length > 0) {
            latest.current.onDrop(payload.paths, dropTargetAt(payload.position));
          }
        }
      })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [latest]);
}

/** Whether the time `iso` has passed; turns true by itself when it does. */
export function useExpired(iso: string | undefined): boolean {
  const [expired, setExpired] = useState(false);
  useEffect(() => {
    if (!iso) {
      setExpired(false);
      return;
    }
    const left = Date.parse(iso) - Date.now();
    setExpired(left <= 0);
    if (left <= 0) return;
    // Timers are capped at about 24.8 days; an invite lasts minutes.
    const timer = window.setTimeout(() => setExpired(true), Math.min(left, 2 ** 31 - 1));
    return () => window.clearTimeout(timer);
  }, [iso]);
  return expired;
}
