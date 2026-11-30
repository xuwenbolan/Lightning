// Requests others made to this device, and this device's direct sends, as the main window
// works with them: which request the bar is on, the details sheet, and the actions with their
// failures kept next to the row they belong to. The lists themselves are the core's
// (`offers_updated`, kept by state/core-data.ts); this only adds what the user did here.
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { announce } from "@/lib/announce";
import { copyText } from "@/lib/copy";
import { toProblem, type Problem } from "@/lib/errors";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { summaryText } from "@/lib/summary";
import { formatBytes } from "@/lib/utils";
import { api, type IncomingOffer, type OutgoingOffer, type ShareRecord } from "@/lib/tauri";
import { pendingRequests, type AlwaysAccept } from "./requests-model";

export type { AlwaysAccept };

export type RequestAction = "accept" | "ignore" | "block";
export type SendAction = "cancel" | "link" | "again";

export interface RequestCenter {
  /** Pending requests, newest first. */
  pending: IncomingOffer[];
  /** The request the bar is on (`resolveSlot`'s focus). */
  focusId: string | null;
  setFocusId: (id: string | null) => void;
  /** Bumped to ask the bar to move keyboard focus to its Accept button. */
  focusRequestTick: number;
  /** The request that focus was asked for with the last tick (none: the one in the slot). */
  focusRequestId: string | null;
  /** Show the request `id` in the bar and put keyboard focus on its Accept button. */
  focusRequest: (id?: string) => void;

  /** The request whose details sheet is open. */
  details: { id: string; instant: boolean } | null;
  openDetails: (id: string, options?: { instant?: boolean }) => void;
  closeDetails: () => void;

  busy: Readonly<Record<string, RequestAction | SendAction>>;
  problems: Readonly<Record<string, Problem>>;
  accept: (offer: IncomingOffer, options?: { alwaysAccept?: AlwaysAccept }) => Promise<boolean>;
  ignore: (offer: IncomingOffer) => Promise<boolean>;
  block: (offer: IncomingOffer) => Promise<boolean>;

  /** Ended sends the user took off the strip. */
  dismissed: ReadonlySet<string>;
  dismissSend: (id: string) => void;
  /** Sends cancelled here in the last two seconds ("Cancelled" before the row leaves). */
  cancelled: ReadonlySet<string>;
  cancelSend: (offer: OutgoingOffer) => Promise<void>;
  copyLinkInstead: (offer: OutgoingOffer) => Promise<void>;
}

/** Lists that arrive this soon after the window opened are what was there, not news. */
const BASELINE_MS = 3000;
/** How long a send cancelled here keeps its "Cancelled" row. */
const CANCELLED_MS = 2000;

export function useRequestCenter({
  t,
  locale,
  incoming,
  outgoing,
  onShare,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  incoming: IncomingOffer[];
  outgoing: OutgoingOffer[];
  /** A link was made ("Copy Link Instead"): it is one of this device's shares now. */
  onShare: (share: ShareRecord) => void;
}): RequestCenter {
  // Re-sorted only when the list changes; the clock is read again on the next change.
  const pending = useMemo(() => pendingRequests(incoming), [incoming]);
  const [focusId, setFocusId] = useState<string | null>(null);
  const [focusRequestTick, setTick] = useState(0);
  const [focusRequestId, setFocusRequestId] = useState<string | null>(null);
  const [details, setDetails] = useState<{ id: string; instant: boolean } | null>(null);
  const [busy, setBusy] = useState<Record<string, RequestAction | SendAction>>({});
  const [problems, setProblems] = useState<Record<string, Problem>>({});
  const [dismissed, setDismissed] = useState<ReadonlySet<string>>(new Set());
  const [cancelled, setCancelled] = useState<ReadonlySet<string>>(new Set());
  const running = useRef(new Set<string>());
  const timers = useRef(new Set<number>());
  useEffect(() => {
    const pendingTimers = timers.current;
    return () => pendingTimers.forEach((id) => window.clearTimeout(id));
  }, []);

  // Said aloud as it happens (design-w2 3.4 / 4.4): a new request (the bar does not take
  // focus), and a send reaching the receiver, waiting for them, or waiting for them to come
  // online. The lists as first loaded are the baseline, not news.
  const seen = useRef<Map<string, string>>(new Map());
  const mountedAt = useRef(Date.now());
  useEffect(() => {
    const before = seen.current;
    const now = new Map<string, string>();
    for (const offer of incoming) now.set(`in:${offer.id}`, offer.state);
    for (const offer of outgoing) now.set(`out:${offer.id}`, offer.state);
    seen.current = now;
    // The first lists the window loads are the baseline.
    if (before.size === 0 && Date.now() - mountedAt.current < BASELINE_MS) return;
    for (const offer of incoming) {
      if (offer.state === "pending" && !before.has(`in:${offer.id}`)) {
        announce(
          fmt(t.reqAnnounceNew, {
            name: offer.shown_name,
            summary: summaryText(t, locale, offer.summary),
            size: formatBytes(offer.summary.total_bytes),
          }),
        );
      }
    }
    for (const offer of outgoing) {
      const was = before.get(`out:${offer.id}`);
      if (was === offer.state) continue;
      const name = offer.peer_name;
      if (offer.state === "waiting") announce(fmt(t.annWaiting, { name }));
      else if (offer.state === "queued" && was === undefined) announce(fmt(t.annQueued, { name }));
      else if (offer.state === "delivered") announce(fmt(t.annDelivered, { name }));
    }
  }, [incoming, outgoing, t, locale]);

  /** Run `work` for `id` once at a time, keeping its failure for the row. */
  const act = useCallback(
    async (id: string, kind: RequestAction | SendAction, work: () => Promise<void>) => {
      if (running.current.has(id)) return false;
      running.current.add(id);
      setBusy((all) => ({ ...all, [id]: kind }));
      setProblems(({ [id]: _old, ...rest }) => rest);
      try {
        await work();
        return true;
      } catch (error) {
        setProblems((all) => ({ ...all, [id]: toProblem(error) }));
        return false;
      } finally {
        running.current.delete(id);
        setBusy(({ [id]: _done, ...rest }) => rest);
      }
    },
    [],
  );

  const accept = useCallback(
    (offer: IncomingOffer, options: { alwaysAccept?: AlwaysAccept } = {}) =>
      act(offer.id, "accept", async () => {
        const always = options.alwaysAccept;
        if (always?.kind === "person") await api.setContactAutoAccept(always.contactId, true);
        if (always?.kind === "device") {
          await api.updateDeviceOptions(always.deviceId, true, always.syncClipboard);
        }
        await api.acceptOffer(offer.id);
        // The bar follows it while it is received.
        setFocusId(offer.id);
      }),
    [act],
  );

  const ignore = useCallback(
    (offer: IncomingOffer) =>
      act(offer.id, "ignore", async () => {
        await api.ignoreOffer(offer.id);
        announce(t.reqIgnoredAnnounce);
      }),
    [act, t],
  );

  const block = useCallback(
    (offer: IncomingOffer) =>
      act(offer.id, "block", async () => {
        await api.blockOfferSender(offer.id);
        announce(fmt(t.reqBlocked, { name: offer.shown_name }));
      }),
    [act, t],
  );

  const later = useCallback((ms: number, fn: () => void) => {
    const id = window.setTimeout(() => {
      timers.current.delete(id);
      fn();
    }, ms);
    timers.current.add(id);
  }, []);

  const cancelSend = useCallback(
    async (offer: OutgoingOffer) => {
      const ok = await act(offer.id, "cancel", async () => {
        await api.cancelOffer(offer.id);
      });
      if (!ok) return;
      announce(fmt(t.annCancelled, { name: offer.peer_name }));
      setCancelled((ids) => new Set(ids).add(offer.id));
      later(CANCELLED_MS, () =>
        setCancelled((ids) => {
          const next = new Set(ids);
          next.delete(offer.id);
          return next;
        }),
      );
    },
    [act, later, t],
  );

  const copyLinkInstead = useCallback(
    async (offer: OutgoingOffer) => {
      await act(offer.id, "link", async () => {
        const share = await api.copyLinkInstead(offer.id);
        onShare(share);
        // A link to one of this device's own shares (never recorded in the history).
        if (await copyText(share.share_uri, { kind: "own_share_link" })) {
          announce(fmt(t.annLinkInstead, { name: offer.peer_name }));
        } else {
          announce(t.copyFailed, { urgent: true });
        }
      });
    },
    [act, onShare, t],
  );

  return {
    pending,
    focusId,
    setFocusId,
    focusRequestTick,
    focusRequestId,
    focusRequest: useCallback((id?: string) => {
      if (id) setFocusId(id);
      setFocusRequestId(id ?? null);
      setTick((n) => n + 1);
    }, []),
    details,
    openDetails: useCallback(
      (id: string, options: { instant?: boolean } = {}) =>
        setDetails({ id, instant: options.instant ?? false }),
      [],
    ),
    closeDetails: useCallback(() => setDetails(null), []),
    busy,
    problems,
    accept,
    ignore,
    block,
    dismissed,
    dismissSend: useCallback((id: string) => setDismissed((ids) => new Set(ids).add(id)), []),
    cancelled,
    cancelSend,
    copyLinkInstead,
  };
}

/**
 * The main window's request center, for rows rendered deep inside a page (Activity's
 * Requests group places `RequestRow`, which takes its actions from here).
 */
export const RequestCenterContext = createContext<RequestCenter | null>(null);

export function useRequests(): RequestCenter | null {
  return useContext(RequestCenterContext);
}

/** The time, refreshed every `ms`, for text that ages ("Expires in 23 h", rows that leave). */
export function useNow(ms: number): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), ms);
    return () => window.clearInterval(id);
  }, [ms]);
  return now;
}
