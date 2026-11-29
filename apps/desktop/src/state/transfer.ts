// Everything the Transfer page is in the middle of: the files picked, the link options, sends
// and receives that are running and how they ended. It lives above the pages (MainWindow owns
// it), so looking at another page, or leaving through the page's own "Add Device", neither
// empties the selection nor loses the result of something that was still running.
import { useCallback, useEffect, useRef, useState } from "react";
import { copyText } from "@/lib/copy";
import { localProblem, toProblem, type Problem } from "@/lib/errors";
import { describePaths, mergeItems, type PickedItem } from "@/lib/files";
import { extractShareLink, inspectTicket, type TicketPreview } from "@/lib/links";
import { isPhone } from "@/lib/present";
import { DEFAULT_LINK_OPTIONS, shareRequest, type LinkOptions } from "@/lib/share-request";
import { api, type ShareRecord, type TrustedDevice } from "@/lib/tauri";

export type DeviceSend = { kind: "sending" } | { kind: "sent" } | { kind: "error"; problem: Problem };

export interface CreatedShare {
  share: ShareRecord;
  /** The link is on the clipboard. When false the banner says so and offers Copy. */
  copied: boolean;
}

/** One download started from the Receive form. */
export interface ReceiveJob {
  id: number;
  link: string;
  /** What the link says it is; null when it cannot be read. */
  preview: TicketPreview | null;
  state: "running" | "done" | "failed";
  /** Saved paths, once done. */
  files: string[];
  problem: Problem | null;
}

/** How long a tile keeps showing "Sent", and how long it keeps a failure. */
const SENT_MS = 2500;
const FAILED_MS = 8000;
/** Finished receives kept on the Receive tab; the full history is in Activity. */
const KEPT_RECEIVES = 5;

export interface TransferSession {
  tab: "send" | "receive";
  setTab: (tab: "send" | "receive") => void;

  items: PickedItem[];
  addItems: (items: PickedItem[]) => void;
  /** Add paths whose kind is not known yet (dropped, pasted). */
  addPaths: (paths: string[]) => Promise<void>;
  removeItem: (path: string) => void;

  deviceSends: Record<string, DeviceSend>;
  /** Send `paths` to a trusted device. Its tile shows the progress and the result. */
  sendTo: (device: TrustedDevice, paths: string[]) => Promise<void>;

  options: LinkOptions;
  setOptions: (patch: Partial<LinkOptions>) => void;
  optionsOpen: boolean;
  setOptionsOpen: (open: boolean) => void;
  creating: boolean;
  created: CreatedShare | null;
  dismissCreated: () => void;
  /** Mark the banner's link as copied after the user used its Copy button. */
  markCopied: () => void;
  /** The last failed send or create; shown in the page's status bar. */
  sendProblem: Problem | null;
  clearSendProblem: () => void;
  createLink: () => Promise<void>;

  ticket: string;
  setTicket: (text: string) => void;
  ticketPassword: string;
  setTicketPassword: (text: string) => void;
  /** Why the form could not start a receive (not a link, already running). */
  ticketProblem: Problem | null;
  receives: ReceiveJob[];
  /** Start downloading the link in the form. The form is free again at once. */
  receive: () => void;
  dismissReceive: (id: number) => void;
  /** Put a failed receive's link back into the form, to try again (with a password, say). */
  retryReceive: (job: ReceiveJob) => void;
  /** A share link arrived from outside the form (pasted on any page): show it in the form. */
  offerLink: (link: string) => void;
  /** Such a link is in the form and the form has not moved focus to it yet. */
  linkOffered: boolean;
  linkOfferHandled: () => void;
}

export function useTransferSession(onShare: (share: ShareRecord) => void): TransferSession {
  const [tab, setTab] = useState<"send" | "receive">("send");
  const [items, setItems] = useState<PickedItem[]>([]);
  const [deviceSends, setDeviceSends] = useState<Record<string, DeviceSend>>({});
  const [options, setOptionsState] = useState<LinkOptions>(DEFAULT_LINK_OPTIONS);
  const [optionsOpen, setOptionsOpen] = useState(false);
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<CreatedShare | null>(null);
  const [sendProblem, setSendProblem] = useState<Problem | null>(null);
  const [ticket, setTicketText] = useState("");
  const [ticketPassword, setTicketPassword] = useState("");
  const [ticketProblem, setTicketProblem] = useState<Problem | null>(null);
  const [receives, setReceives] = useState<ReceiveJob[]>([]);
  const [linkOffered, setLinkOffered] = useState(false);

  const timers = useRef(new Map<string, number>());
  useEffect(() => {
    const pending = timers.current;
    return () => pending.forEach((id) => window.clearTimeout(id));
  }, []);
  /** Drop a tile's result after a while, unless something newer replaced it meanwhile. */
  const expireSend = useCallback((deviceId: string, shown: DeviceSend, ms: number) => {
    window.clearTimeout(timers.current.get(deviceId));
    timers.current.set(
      deviceId,
      window.setTimeout(() => {
        timers.current.delete(deviceId);
        setDeviceSends((sends) => {
          if (sends[deviceId] !== shown) return sends;
          const { [deviceId]: _expired, ...rest } = sends;
          return rest;
        });
      }, ms),
    );
  }, []);

  const addItems = useCallback((incoming: PickedItem[]) => {
    setItems((current) => mergeItems(current, incoming));
  }, []);
  const addPaths = useCallback(
    async (paths: string[]) => addItems(await describePaths(paths)),
    [addItems],
  );
  const removeItem = useCallback(
    (path: string) => setItems((current) => current.filter((item) => item.path !== path)),
    [],
  );
  /** What was sent leaves the selection; anything added while it was on its way stays. */
  const removeSent = useCallback((paths: string[]) => {
    const sent = new Set(paths);
    setItems((current) => current.filter((item) => !sent.has(item.path)));
  }, []);

  const sending = useRef(new Set<string>());
  const sendTo = useCallback(
    async (device: TrustedDevice, paths: string[]) => {
      if (paths.length === 0 || sending.current.has(device.id)) return;
      sending.current.add(device.id);
      setSendProblem(null);
      setDeviceSends((sends) => ({ ...sends, [device.id]: { kind: "sending" } }));
      let shown: DeviceSend;
      try {
        if (isPhone(device)) {
          // A phone has no P2P node: the files wait in a queue it downloads from the bridge page.
          await api.queueForPhone(device.id, paths);
        } else {
          // A direct send is not a link: it is followed through `offers_updated`.
          await api.sendToDevice(device.id, paths);
        }
        shown = { kind: "sent" };
        removeSent(paths);
      } catch (error) {
        const problem = toProblem(error);
        shown = { kind: "error", problem };
        setSendProblem(problem);
      } finally {
        sending.current.delete(device.id);
      }
      setDeviceSends((sends) => ({ ...sends, [device.id]: shown }));
      expireSend(device.id, shown, shown.kind === "sent" ? SENT_MS : FAILED_MS);
    },
    [removeSent, expireSend],
  );

  const setOptions = useCallback(
    (patch: Partial<LinkOptions>) => setOptionsState((current) => ({ ...current, ...patch })),
    [],
  );

  // Read synchronously: two presses of ⌘↩ can arrive before React renders the first one.
  const creatingNow = useRef(false);
  const createLink = useCallback(async () => {
    const request = shareRequest(
      items.map((item) => item.path),
      options,
    );
    if (!request || creatingNow.current) return;
    creatingNow.current = true;
    setCreating(true);
    setSendProblem(null);
    try {
      const share = await api.createShare(request);
      onShare(share);
      removeSent(request.paths);
      // The link is the whole point of creating a share, so put it on the clipboard right away.
      setCreated({ share, copied: await copyText(share.share_uri) });
    } catch (error) {
      setSendProblem(toProblem(error));
    } finally {
      creatingNow.current = false;
      setCreating(false);
    }
  }, [items, options, onShare, removeSent]);

  const setTicket = useCallback((text: string) => {
    // A link pasted with the sentence around it ("here you go: lightning://…") is the link.
    setTicketText(extractShareLink(text) ?? text);
    setTicketProblem(null);
  }, []);

  const nextJob = useRef(1);
  /** Links being downloaded now; a ref for the same reason as `creatingNow`. */
  const receiving = useRef(new Set<string>());
  const finishReceive = useCallback((id: number, patch: Partial<ReceiveJob>) => {
    setReceives((jobs) => jobs.map((job) => (job.id === id ? { ...job, ...patch } : job)));
  }, []);
  const receive = useCallback(() => {
    const link = extractShareLink(ticket);
    if (!link) {
      if (ticket.trim()) setTicketProblem(localProblem("invalid_ticket"));
      return;
    }
    // The same link twice at once would download the same files into the same folder.
    if (receiving.current.has(link)) return;
    receiving.current.add(link);
    const id = nextJob.current++;
    const job: ReceiveJob = {
      id,
      link,
      preview: inspectTicket(link),
      state: "running",
      files: [],
      problem: null,
    };
    setReceives((jobs) => {
      const finished = jobs.filter((other) => other.state !== "running");
      const dropped = new Set(finished.slice(KEPT_RECEIVES).map((other) => other.id));
      return [job, ...jobs.filter((other) => !dropped.has(other.id))];
    });
    // The download is not awaited here: its row is in Activity, and the form takes the next link.
    api
      .receiveTicket(link, ticketPassword.trim() || undefined)
      .then(
        (files) => finishReceive(id, { state: "done", files }),
        (error) => finishReceive(id, { state: "failed", problem: toProblem(error) }),
      )
      .finally(() => receiving.current.delete(link));
    setTicketText("");
    setTicketPassword("");
    setTicketProblem(null);
  }, [ticket, ticketPassword, finishReceive]);

  const dismissReceive = useCallback(
    (id: number) => setReceives((jobs) => jobs.filter((job) => job.id !== id)),
    [],
  );
  const retryReceive = useCallback(
    (job: ReceiveJob) => {
      dismissReceive(job.id);
      setTicketText(job.link);
      setTicketProblem(null);
    },
    [dismissReceive],
  );
  const offerLink = useCallback((link: string) => {
    setTab("receive");
    setTicketText(link);
    setTicketPassword("");
    setTicketProblem(null);
    setLinkOffered(true);
  }, []);

  return {
    tab,
    setTab,
    items,
    addItems,
    addPaths,
    removeItem,
    deviceSends,
    sendTo,
    options,
    setOptions,
    optionsOpen,
    setOptionsOpen,
    creating,
    created,
    dismissCreated: useCallback(() => setCreated(null), []),
    markCopied: useCallback(() => setCreated((c) => c && { ...c, copied: true }), []),
    sendProblem,
    clearSendProblem: useCallback(() => setSendProblem(null), []),
    createLink,
    ticket,
    setTicket,
    ticketPassword,
    setTicketPassword,
    ticketProblem,
    receives,
    receive,
    dismissReceive,
    retryReceive,
    offerLink,
    linkOffered,
    linkOfferHandled: useCallback(() => setLinkOffered(false), []),
  };
}
