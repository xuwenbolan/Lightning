import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowUpFromLine, Search } from "lucide-react";
import { DeviceTile } from "@/components/DeviceTile";
import { ErrorText } from "@/components/ErrorText";
import { PersonTile } from "@/components/PersonTile";
import {
  Group,
  PushButton,
  SearchField,
  Section,
  Segmented,
  StatusText,
} from "@/components/ui/primitives";
import { copyText } from "@/lib/copy";
import { toProblem, type Problem } from "@/lib/errors";
import { describePaths, mergeItems, pickPaths, type PickedItem } from "@/lib/files";
import { useCopy, useFileDrop, useLatest, useTauriEvent } from "@/lib/hooks";
import { dictionaries, fmt, type SupportedLocale } from "@/lib/i18n";
import { pathsFromText } from "@/lib/links";
import { baseName } from "@/lib/paths";
import { liveSendFor } from "@/lib/people";
import { isPhone } from "@/lib/present";
import { DEFAULT_LINK_OPTIONS, shareRequest } from "@/lib/share-request";
import { summaryText } from "@/lib/summary";
import {
  api,
  defaultStorage,
  type AppBootstrapState,
  type OutgoingOffer,
  type ShareRecord,
} from "@/lib/tauri";
import { isImeEnter, isMod, shortcut } from "@/lib/utils";
import type { CoreData } from "@/state/core-data";
import {
  filterTargets,
  recentTargets,
  targetDropKey,
  targetId,
  targetName,
  type SendTarget,
} from "@/state/requests-model";
import { useNow } from "@/state/requests";

/** After a send or a copied link, the window says so for this long and then gets out of the way. */
const DONE_HIDE_MS = 1200;
/** Targets shown before the search field is used. */
const SHOWN_TARGETS = 8;

/**
 * Quick Send: a small always-on-top window for one thing, getting files to a device, to a
 * person or into a link (design-w2 4.5). It opens from the global shortcut, the tray menu and
 * Explorer's "Send with Lightning", so it takes files every way a window can: the paths
 * Explorer hands over, a drop, the file dialog, pasted paths. Every opening starts empty; Esc
 * puts it away, and a send that was started carries on.
 */
export function QuickSend({
  locale,
  state,
  data,
}: {
  locale: SupportedLocale;
  state: AppBootstrapState;
  data: CoreData;
}) {
  const t = dictionaries[locale];
  const { devices, presence, contacts, contactPresence, outgoing, transfers } = data;
  const cloudConfigured = defaultStorage(state.config.storage) !== null;
  const now = useNow(5000);

  const [items, setItems] = useState<PickedItem[]>([]);
  const [mode, setMode] = useState(DEFAULT_LINK_OPTIONS.mode);
  const [query, setQuery] = useState("");
  const [created, setCreated] = useState<{ share: ShareRecord; copied: boolean } | null>(null);
  const [creating, setCreating] = useState(false);
  const [starting, setStarting] = useState<string | null>(null);
  const [sent, setSent] = useState<string | null>(null);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [dropHover, setDropHover] = useState<string | null | undefined>(undefined);
  const busy = creating || starting !== null;
  /** The files on screen were sent or turned into a link: what arrives next is a new batch. */
  const batchDone = created !== null || sent !== null;
  const search = useRef<HTMLInputElement>(null);
  const grid = useRef<HTMLDivElement>(null);

  const hideTimer = useRef<number | undefined>(undefined);
  const hide = useCallback(() => {
    window.clearTimeout(hideTimer.current);
    // Through Rust, which also empties the path queue and gives focus back (macOS).
    void api.hideCurrentWindow().catch(() => {});
  }, []);
  const hideSoon = () => {
    window.clearTimeout(hideTimer.current);
    hideTimer.current = window.setTimeout(hide, DONE_HIDE_MS);
  };
  useEffect(() => () => window.clearTimeout(hideTimer.current), []);

  // Each opening is its own session. A send or a link still on its way when the window is put
  // away belongs to the old one: its result must neither show up in nor hide the next opening.
  const session = useRef(0);
  const creatingNow = useRef(false);
  const reset = useCallback(() => {
    session.current++;
    creatingNow.current = false;
    window.clearTimeout(hideTimer.current);
    setItems([]);
    setCreated(null);
    setCreating(false);
    setStarting(null);
    setSent(null);
    setProblem(null);
    setQuery("");
    setMode(DEFAULT_LINK_OPTIONS.mode);
  }, []);

  const batch = useLatest(batchDone);
  const addItems = useCallback(
    (incoming: PickedItem[]) => {
      if (incoming.length === 0) return;
      if (batch.current) {
        reset();
        setItems(incoming);
      } else {
        setItems((current) => mergeItems(current, incoming));
      }
    },
    [batch, reset],
  );

  // Explorer starts one process per selected file, so paths trickle in, some before this
  // webview was listening. The event only says "something is waiting": collect on every
  // signal and once at start. Cleared when the window is hidden, never when it is shown
  // (Explorer shows it again for each file).
  const drain = useCallback(async () => {
    const waiting = await api.takeQuickSendPaths().catch(() => []);
    if (waiting.length > 0) addItems(await describePaths(waiting));
  }, [addItems]);
  useEffect(() => void drain(), [drain]);
  useTauriEvent(api.onQuickSendPaths, () => void drain());
  useTauriEvent(api.onWindowHidden, (label) => {
    if (label === "quick-send") reset();
  });

  // With files on hand, typing goes straight into the search.
  const hasItems = items.length > 0;
  useEffect(() => {
    if (hasItems && !batchDone) search.current?.focus();
  }, [hasItems, batchDone]);

  async function pick(folder: boolean, replace = false) {
    try {
      const picked = await pickPaths(folder);
      if (replace && picked.length > 0) {
        reset();
        setItems(picked);
      } else {
        addItems(picked);
      }
    } catch (error) {
      // The dialog is a permission of the window (handoff/web.md asks for it here).
      setProblem(toProblem(error));
    }
  }

  /**
   * Send `paths` to `target`. `newBatch`: the files were dropped after the last batch was done
   * and have just replaced it (this render's `busy` / `batchDone` still describe the old one).
   */
  async function sendTo(
    target: SendTarget,
    paths = items.map((item) => item.path),
    { newBatch = false } = {},
  ) {
    if (paths.length === 0 || (!newBatch && (busy || batchDone))) return;
    const mine = session.current;
    const name = targetName(target);
    setProblem(null);
    setStarting(targetId(target));
    try {
      let offer: OutgoingOffer | null = null;
      if (target.kind === "person") offer = await api.sendToContact(target.contact.id, paths);
      else if (isPhone(target.device)) await api.queueForPhone(target.device.id, paths);
      else offer = await api.sendToDevice(target.device.id, paths);
      if (mine !== session.current) return;
      // Said once the send is on its way; the tile keeps following it until the window hides.
      setSent(
        offer === null
          ? fmt(t.deviceQueuedFor, { name })
          : offer.state === "queued"
            ? fmt(t.annQueued, { name })
            : offer.state === "accepted"
              ? fmt(t.annAccepted, { name })
              : fmt(t.annWaiting, { name }),
      );
      hideSoon();
    } catch (error) {
      // The window stays open with the reason.
      if (mine === session.current) setProblem(toProblem(error));
    } finally {
      if (mine === session.current) setStarting(null);
    }
  }

  const request = shareRequest(
    items.map((item) => item.path),
    { ...DEFAULT_LINK_OPTIONS, mode },
  );
  const canCreate = request !== null && !busy && !batchDone;
  async function createLink() {
    if (!request || !canCreate || creatingNow.current) return;
    const mine = session.current;
    creatingNow.current = true;
    setCreating(true);
    setProblem(null);
    try {
      const share = await api.createShare(request);
      // Put away before the link was ready: the user has moved on, and their clipboard is
      // left alone. The share itself is listed in the main window's Activity.
      if (mine !== session.current) return;
      const copied = await copyText(share.share_uri, { kind: "own_share_link" });
      if (mine !== session.current) return;
      setCreated({ share, copied });
      // With the link on the clipboard there is nothing left to do here. If the clipboard
      // refused, the window stays: the link is shown with a Copy button.
      if (copied) hideSoon();
    } catch (error) {
      if (mine === session.current) setProblem(toProblem(error));
    } finally {
      if (mine === session.current) {
        creatingNow.current = false;
        setCreating(false);
      }
    }
  }

  const all = recentTargets(devices, contacts, outgoing, presence, contactPresence);
  const filtered = filterTargets(all, query);
  const shown = query.trim() ? filtered : filtered.slice(0, SHOWN_TARGETS);

  useFileDrop({
    onHover: setDropHover,
    onLeave: () => setDropHover(undefined),
    onDrop: async (paths, target) => {
      const dropped = await describePaths(paths);
      const onto = target ? all.find((candidate) => targetDropKey(candidate) === target) : undefined;
      const newBatch = batchDone;
      const everything = newBatch ? dropped : mergeItems(items, dropped);
      // After a batch was done this starts a new one (a new session) before the send below.
      addItems(dropped);
      // Dropped onto a target: that is where everything in the window goes.
      if (onto) {
        void sendTo(
          onto,
          everything.map((item) => item.path),
          { newBatch },
        );
      }
    },
  });

  const keys = useLatest({ pick, createLink, hide, addItems });
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      const now = keys.current;
      if (e.key === "Escape" && !e.isComposing) {
        now.hide();
      } else if (isMod(e) && e.key === "Enter" && !isImeEnter(e)) {
        e.preventDefault();
        void now.createLink();
      } else if (isMod(e) && !e.altKey && e.key.toLowerCase() === "o") {
        e.preventDefault();
        void now.pick(e.shiftKey);
      }
    }
    // Paths copied as text ("Copy as Pathname" in Finder, "Copy as path" in Explorer). Text
    // pasted into the search field stays there.
    async function onPaste(e: ClipboardEvent) {
      if (e.target instanceof HTMLInputElement) return;
      const paths = pathsFromText(e.clipboardData?.getData("text") ?? "");
      if (paths.length === 0) return;
      e.preventDefault();
      keys.current.addItems(await describePaths(paths));
    }
    window.addEventListener("keydown", onKey);
    window.addEventListener("paste", onPaste);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("paste", onPaste);
    };
  }, [keys]);

  const copyLink = useCopy({ copied: t.copied, failed: t.copyFailed }, { kind: "own_share_link" });

  /** Arrow keys move by tile in the grid; ↑ from the first row goes back to the search. */
  function onGridKey(e: React.KeyboardEvent) {
    const tiles = [...(grid.current?.querySelectorAll<HTMLElement>(".lt-tile") ?? [])];
    const at = tiles.indexOf(document.activeElement as HTMLElement);
    if (at < 0) return;
    const columns = tiles.filter((tile) => tile.offsetTop === tiles[0].offsetTop).length || 1;
    const steps: Record<string, number> = {
      ArrowRight: 1,
      ArrowLeft: -1,
      ArrowDown: columns,
      ArrowUp: -columns,
    };
    const step = steps[e.key];
    if (step === undefined) return;
    e.preventDefault();
    const next = at + step;
    if (next < 0) search.current?.focus();
    else tiles[Math.min(next, tiles.length - 1)]?.focus();
  }

  const dragging = dropHover !== undefined;
  const first = items[0];
  const itemsText = first
    ? summaryText(t, locale, {
        name: baseName(first.path),
        file_count: items.length,
        total_bytes: 0,
        is_dir: first.folder,
        top_names: items.map((item) => baseName(item.path)),
      })
    : "";

  let status: React.ReactNode = <StatusText />;
  if (problem) {
    status = <ErrorText t={t} problem={problem} />;
  } else if (created) {
    status = created.copied ? (
      <StatusText tone="ok">{t.quickCopied}</StatusText>
    ) : (
      <StatusText tone="danger">{t.copyFailed}</StatusText>
    );
  } else if (sent) {
    status = <StatusText tone="ok">{sent}</StatusText>;
  }

  return (
    <div className="lt-app lt-popup" data-tauri-drag-region>
      <div className="lt-popup-body lt-qs-body">
        {items.length === 0 ? (
          <div className="lt-drop" data-active={dragging || undefined}>
            <ArrowUpFromLine className="lt-drop-icon" strokeWidth={1.5} aria-hidden />
            <h1 className="lt-drop-title">{t.quickSendTitle}</h1>
            <div className="lt-secondary lt-small">
              {state.platform === "windows" ? t.quickSendEmptyWindows : t.quickSendEmpty}
            </div>
            <div className="lt-drop-actions">
              <PushButton autoFocus title={shortcut("O")} onClick={() => pick(false)}>
                {t.pickFiles}
              </PushButton>
              <PushButton title={shortcut("O", { shift: true })} onClick={() => pick(true)}>
                {t.pickFolder}
              </PushButton>
            </div>
          </div>
        ) : created && !created.copied ? (
          // The link exists but could not be put on the clipboard: show it, with a button
          // whose click is a fresh user gesture.
          <Section>
            <Group>
              <div className="lt-row lt-row-stack">
                <div className="lt-link-field">
                  <span className="lt-mono lt-secondary lt-truncate lt-selectable flex-1">
                    {created.share.share_uri}
                  </span>
                  <PushButton
                    autoFocus
                    onClick={async () => {
                      if (!(await copyLink.copy(created.share.share_uri))) return;
                      setCreated({ ...created, copied: true });
                      hideSoon();
                    }}
                  >
                    {t.copyLink}
                  </PushButton>
                </div>
              </div>
            </Group>
          </Section>
        ) : (
          <>
            <div className="lt-qs-head" data-active={(dragging && dropHover === null) || undefined}>
              <span className="lt-truncate" title={items.map((item) => item.path).join("\n")}>
                {itemsText}
              </span>
              {!batchDone && (
                <button
                  type="button"
                  className="lt-link"
                  title={shortcut("O")}
                  disabled={busy}
                  onClick={() => void pick(false, true)}
                >
                  {t.qsChange}
                </button>
              )}
            </div>
            {all.length === 0 ? (
              <div className="lt-qs-empty">
                <p className="lt-secondary">{t.qsNoTargets}</p>
                <PushButton onClick={() => void api.showMainWindow().catch(() => {})}>
                  {t.qsOpenApp}
                </PushButton>
              </div>
            ) : (
              <>
                <SearchField
                  ref={search}
                  icon={<Search aria-hidden />}
                  placeholder={t.pickerSearch}
                  aria-label={t.pickerSearch}
                  value={query}
                  disabled={batchDone}
                  onChange={(e) => setQuery(e.currentTarget.value)}
                  onKeyDown={(e) => {
                    const field = e.currentTarget;
                    const atEnd = field.selectionStart === field.value.length;
                    if (e.key === "Enter" && !isImeEnter(e) && !isMod(e)) {
                      e.preventDefault();
                      if (filtered[0]) void sendTo(filtered[0]);
                    } else if (
                      (e.key === "ArrowDown" || (e.key === "ArrowRight" && atEnd)) &&
                      shown.length > 0
                    ) {
                      e.preventDefault();
                      grid.current?.querySelector<HTMLElement>(".lt-tile")?.focus();
                    }
                  }}
                />
                {shown.length === 0 ? (
                  <p className="lt-secondary lt-small">{fmt(t.pickerEmpty, { q: query.trim() })}</p>
                ) : (
                  <div
                    ref={grid}
                    className="lt-tiles lt-qs-grid"
                    role="group"
                    aria-label={t.qsTargets}
                    onKeyDown={onGridKey}
                  >
                    {shown.map((target) => {
                      const id = targetId(target);
                      const send = liveSendFor(outgoing, target.kind, id, now);
                      const hover = dropHover === targetDropKey(target);
                      return target.kind === "device" ? (
                        <DeviceTile
                          key={id}
                          t={t}
                          locale={locale}
                          device={target.device}
                          presence={presence[id]}
                          send={send}
                          transfers={transfers}
                          starting={starting === id ? { kind: "sending" } : undefined}
                          armed={!busy && !batchDone}
                          dropHover={hover}
                          busy={busy || batchDone}
                          onSend={() => void sendTo(target)}
                        />
                      ) : (
                        <PersonTile
                          key={id}
                          t={t}
                          locale={locale}
                          contact={target.contact}
                          presence={contactPresence[id]}
                          send={send}
                          transfers={transfers}
                          starting={starting === id ? { kind: "sending" } : undefined}
                          armed={!busy && !batchDone}
                          dropHover={hover}
                          onSend={() => void sendTo(target)}
                        />
                      );
                    })}
                  </div>
                )}
              </>
            )}
          </>
        )}
      </div>

      <footer className="lt-actionbar">
        {status}
        {items.length > 0 && (
          <div className="lt-actionbar-actions">
            {cloudConfigured && (
              <Segmented
                label={t.linkMethod}
                value={mode}
                onChange={setMode}
                options={[
                  { value: "p2p_seeding", label: t.methodDirect },
                  { value: "open_list_archive", label: t.methodCloud },
                ]}
              />
            )}
            {/* The tiles are the main way out of this window; a link is the alternative. */}
            <PushButton disabled={!canCreate} onClick={createLink} title={shortcut("Enter")}>
              {creating ? t.creatingShare : t.createLink}
            </PushButton>
          </div>
        )}
      </footer>
    </div>
  );
}
