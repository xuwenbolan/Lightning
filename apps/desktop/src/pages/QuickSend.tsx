import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowUpFromLine, Plus, X } from "lucide-react";
import { DeviceTile } from "@/components/DeviceTile";
import { ErrorText } from "@/components/ErrorText";
import {
  Group,
  IconButton,
  PushButton,
  Row,
  Section,
  SectionHead,
  Segmented,
  StatusText,
} from "@/components/ui/primitives";
import { copyText } from "@/lib/copy";
import { toProblem, type Problem } from "@/lib/errors";
import { describePaths, mergeItems, pickPaths, type PickedItem } from "@/lib/files";
import { useAction, useCopy, useFileDrop, useLatest, useTauriEvent } from "@/lib/hooks";
import { dictionaries, fmt, type SupportedLocale } from "@/lib/i18n";
import { pathsFromText } from "@/lib/links";
import { baseName } from "@/lib/paths";
import { canReceiveNow, fileIcon, isPhone } from "@/lib/present";
import { DEFAULT_LINK_OPTIONS, shareRequest } from "@/lib/share-request";
import { api, type AppBootstrapState, type ShareRecord, type TrustedDevice } from "@/lib/tauri";
import { isImeEnter, isMod, shortcut } from "@/lib/utils";
import type { CoreData } from "@/state/core-data";
import type { DeviceSend } from "@/state/transfer";

/** After a send or a copied link, the window says so for this long and then gets out of the way. */
const DONE_HIDE_MS = 1400;

/**
 * Quick Send: a small always-on-top window for one thing, getting files to a device or into a
 * link. It opens from the global shortcut, the tray menu and Explorer's "Send with Lightning",
 * so it takes files every way a window can: the paths Explorer hands over, a drop, the file
 * dialog, pasted paths. Every opening starts empty; Esc puts it away.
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
  const { devices, presence } = data;
  const openlistConfigured = state.config.openlist.endpoint_url.trim() !== "";

  const [items, setItems] = useState<PickedItem[]>([]);
  const [mode, setMode] = useState(DEFAULT_LINK_OPTIONS.mode);
  const [created, setCreated] = useState<{ share: ShareRecord; copied: boolean } | null>(null);
  const [creating, setCreating] = useState(false);
  const [sends, setSends] = useState<Record<string, DeviceSend>>({});
  const [sentTo, setSentTo] = useState<TrustedDevice | null>(null);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [dropHover, setDropHover] = useState<string | null | undefined>(undefined);
  const busy = creating || Object.values(sends).some((send) => send.kind === "sending");
  /** The files on screen were sent or turned into a link: what arrives next is a new batch. */
  const batchDone = created !== null || sentTo !== null;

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
    setSends({});
    setSentTo(null);
    setProblem(null);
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

  async function pick(folder: boolean) {
    try {
      addItems(await pickPaths(folder));
    } catch (error) {
      // The dialog is a permission of the window (handoff/web.md asks for it here).
      setProblem(toProblem(error));
    }
  }

  async function sendTo(device: TrustedDevice, paths = items.map((item) => item.path)) {
    if (paths.length === 0 || busy) return;
    const mine = session.current;
    setProblem(null);
    setSends((all) => ({ ...all, [device.id]: { kind: "sending" } }));
    try {
      if (isPhone(device)) await api.queueForPhone(device.id, paths);
      else await api.sendToDevice(device.id, paths);
      if (mine !== session.current) return;
      setSends((all) => ({ ...all, [device.id]: { kind: "sent" } }));
      setSentTo(device);
      hideSoon();
    } catch (error) {
      if (mine !== session.current) return;
      const failure = toProblem(error);
      setSends((all) => ({ ...all, [device.id]: { kind: "error", problem: failure } }));
      setProblem(failure);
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
      const copied = await copyText(share.share_uri);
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

  useFileDrop({
    onHover: setDropHover,
    onLeave: () => setDropHover(undefined),
    onDrop: async (paths, target) => {
      const dropped = await describePaths(paths);
      const device = target?.startsWith("device:")
        ? devices.find((d) => `device:${d.id}` === target)
        : undefined;
      const all = batchDone ? dropped : mergeItems(items, dropped);
      addItems(dropped);
      // Dropped onto a device: that is where everything in the window goes.
      if (device) {
        void sendTo(
          device,
          all.map((item) => item.path),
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
    // Paths copied as text ("Copy as Pathname" in Finder, "Copy as path" in Explorer).
    async function onPaste(e: ClipboardEvent) {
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

  const copyLink = useCopy({ copied: t.copied, failed: t.copyFailed });
  const explorerMenu = useAction(() => api.registerWin11ContextMenu(true));
  const [menuAdded, setMenuAdded] = useState(false);

  const ready = (d: TrustedDevice) => canReceiveNow(d, presence[d.id]);
  const targets = [...devices].sort(
    (a, b) => Number(ready(b)) - Number(ready(a)) || a.name.localeCompare(b.name),
  );
  const dragging = dropHover !== undefined;

  let status: React.ReactNode = <StatusText />;
  if (problem) {
    status = <ErrorText t={t} problem={problem} />;
  } else if (created) {
    status = created.copied ? (
      <StatusText tone="ok">{t.quickCopied}</StatusText>
    ) : (
      <StatusText tone="danger">{t.copyFailed}</StatusText>
    );
  } else if (sentTo) {
    status = (
      <StatusText tone="ok">
        {fmt(isPhone(sentTo) ? t.deviceQueuedFor : t.deviceSentTo, { name: sentTo.name })}
      </StatusText>
    );
  } else if (items.length > 0) {
    status = <StatusText>{fmt(t.itemsSelected, { n: items.length })}</StatusText>;
  }

  return (
    <div className="lt-app lt-popup" data-tauri-drag-region>
      <div className="lt-popup-body">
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
            {state.platform === "windows" && (
              // The Explorer entry does not exist until the user adds it; offer it where the
              // text mentions it.
              <div className="lt-drop-actions">
                {menuAdded ? (
                  <StatusText tone="ok">{t.winMenuAdded}</StatusText>
                ) : explorerMenu.problem ? (
                  <ErrorText t={t} problem={explorerMenu.problem} />
                ) : (
                  <button
                    type="button"
                    className="lt-link"
                    disabled={explorerMenu.pending}
                    onClick={async () => setMenuAdded(await explorerMenu.run())}
                  >
                    {t.quickAddExplorerMenu}
                  </button>
                )}
              </div>
            )}
          </div>
        ) : (
          <>
            <Section>
              <Group active={dragging && dropHover === null}>
                <div className="lt-filelist" role="list" aria-label={t.selectedFiles}>
                  {items.map((item) => {
                    const Icon = fileIcon(item.path, item.folder);
                    const name = baseName(item.path);
                    return (
                      <Row
                        role="listitem"
                        key={item.path}
                        title={item.path}
                        leading={
                          <Icon className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.5} />
                        }
                        label={name}
                      >
                        {!batchDone && (
                          <IconButton
                            aria-label={fmt(t.removeItemNamed, { name })}
                            title={t.removeItem}
                            disabled={busy}
                            onClick={() =>
                              setItems((current) => current.filter((i) => i.path !== item.path))
                            }
                          >
                            <X className="h-3.5 w-3.5" />
                          </IconButton>
                        )}
                      </Row>
                    );
                  })}
                </div>
                {!batchDone && (
                  <div className="lt-row lt-row-links">
                    <button
                      type="button"
                      className="lt-link"
                      title={shortcut("O")}
                      disabled={busy}
                      onClick={() => pick(false)}
                    >
                      <Plus strokeWidth={2} aria-hidden />
                      {t.addFilesShort}
                    </button>
                    <button
                      type="button"
                      className="lt-link"
                      title={shortcut("O", { shift: true })}
                      disabled={busy}
                      onClick={() => pick(true)}
                    >
                      <Plus strokeWidth={2} aria-hidden />
                      {t.addFolderShort}
                    </button>
                  </div>
                )}
              </Group>
            </Section>

            {created && !created.copied ? (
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
                {targets.length > 0 && (
                  <Section>
                    <SectionHead title={t.myDevices} />
                    <div className="lt-tiles">
                      {targets.map((device) => (
                        <DeviceTile
                          key={device.id}
                          t={t}
                          locale={locale}
                          device={device}
                          presence={presence[device.id]}
                          send={sends[device.id]}
                          armed
                          dropHover={dropHover === `device:${device.id}`}
                          busy={busy || batchDone}
                          onSend={() => sendTo(device)}
                        />
                      ))}
                    </div>
                  </Section>
                )}

                <Section note={openlistConfigured ? undefined : t.quickOpenlistNote}>
                  <SectionHead title={t.linkTitle} />
                  <Segmented
                    label={t.linkMethod}
                    value={mode}
                    onChange={setMode}
                    options={[
                      { value: "p2p_seeding", label: t.methodDirect },
                      {
                        value: "open_list_archive",
                        label: t.methodOpenList,
                        disabled: !openlistConfigured,
                      },
                    ]}
                  />
                </Section>
              </>
            )}
          </>
        )}
      </div>

      <footer className="lt-actionbar">
        {status}
        <PushButton
          variant="primary"
          disabled={!canCreate}
          onClick={createLink}
          title={shortcut("Enter")}
        >
          {creating ? t.creatingShare : t.quickCreateBtn}
        </PushButton>
      </footer>
    </div>
  );
}
