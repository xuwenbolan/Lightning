import { useCallback, useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { ArrowUpFromLine, Check, File, Folder, X } from "lucide-react";
import {
  Field,
  Group,
  IconButton,
  PushButton,
  RadioDot,
  Row,
  Section,
  Segmented,
  Select,
  Toggle,
} from "@/components/ui/primitives";
import {
  api,
  isTauri,
  type ArchiveEncryption,
  type ShareMode,
  type ShareRecord,
} from "@/lib/tauri";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";
import { formatBytes } from "@/lib/utils";

interface PickedItem {
  path: string;
  folder: boolean;
}

const LINK_SCHEME = "lightning://";

const baseName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;
const parentDir = (path: string) => path.replace(/[\\/][^\\/]*[\\/]?$/, "");
// Dropped paths carry no type information; a name without an extension is most likely a folder.
const looksLikeFolder = (path: string) => !/\.[^\\/.]+$/.test(baseName(path));

export function SendPage({
  locale,
  downloadDir,
  onShareCreated,
}: {
  locale: SupportedLocale;
  downloadDir: string;
  onShareCreated: (share: ShareRecord) => void;
}) {
  const t = dictionaries[locale];
  const [tab, setTab] = useState<"send" | "receive">("send");
  const [scrolled, setScrolled] = useState(false);

  const [items, setItems] = useState<PickedItem[]>([]);
  const [dragging, setDragging] = useState(false);
  const [mode, setMode] = useState<ShareMode>("p2p_seeding");
  const [encryption, setEncryption] = useState<ArchiveEncryption>("e2ee");
  const [password, setPassword] = useState("");
  const [ttlHours, setTtlHours] = useState("24");
  const [maxDownloads, setMaxDownloads] = useState("");
  const [burnAfterRead, setBurnAfterRead] = useState(false);
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<{ share: ShareRecord; autoCopied: boolean } | null>(null);
  const [justCopied, setJustCopied] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);

  const [recvTicket, setRecvTicket] = useState("");
  const [recvPassword, setRecvPassword] = useState("");
  const [receiving, setReceiving] = useState(false);
  const [recvResult, setRecvResult] = useState<{ ok: boolean; text: string } | null>(null);

  const viaOpenList = mode === "open_list_archive";

  const addItems = useCallback((incoming: PickedItem[]) => {
    setItems((prev) => {
      const known = new Set(prev.map((i) => i.path));
      return [...prev, ...incoming.filter((i) => !known.has(i.path))];
    });
  }, []);

  // Native file drops arrive as a webview event, not as HTML5 drag-and-drop.
  useEffect(() => {
    if (!isTauri()) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    getCurrentWebview()
      .onDragDropEvent(({ payload }) => {
        if (payload.type === "enter" || payload.type === "over") {
          setDragging(true);
        } else if (payload.type === "leave") {
          setDragging(false);
        } else if (payload.type === "drop") {
          setDragging(false);
          setTab("send");
          addItems(payload.paths.map((path) => ({ path, folder: looksLikeFolder(path) })));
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
  }, [addItems]);

  // Pasting a share link anywhere on the page (outside a text field) starts a receive.
  useEffect(() => {
    function onPaste(e: ClipboardEvent) {
      const target = e.target as HTMLElement | null;
      if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA")) return;
      const text = e.clipboardData?.getData("text").trim() ?? "";
      if (!text.startsWith(LINK_SCHEME)) return;
      e.preventDefault();
      setTab("receive");
      setRecvTicket(text);
      setRecvResult(null);
    }
    window.addEventListener("paste", onPaste);
    return () => window.removeEventListener("paste", onPaste);
  }, []);

  async function pick(folder: boolean) {
    if (!isTauri()) return;
    const selected = await open({ multiple: !folder, directory: folder });
    if (!selected) return;
    const list = Array.isArray(selected) ? selected : [selected];
    addItems(list.map((path) => ({ path, folder })));
  }

  async function copyLink(uri: string): Promise<boolean> {
    try {
      await navigator.clipboard.writeText(uri);
      return true;
    } catch {
      return false;
    }
  }

  async function handleCreate() {
    if (items.length === 0 || creating) return;
    setCreating(true);
    setSendError(null);
    try {
      const share = await api.createShare({
        paths: items.map((i) => i.path),
        mode,
        encryption: viaOpenList ? encryption : undefined,
        password: !viaOpenList && password.trim() ? password.trim() : undefined,
        ttl_hours: ttlHours ? Number(ttlHours) : undefined,
        max_downloads: !viaOpenList && maxDownloads ? Number(maxDownloads) : undefined,
        burn_after_read: !viaOpenList && burnAfterRead,
      });
      // The link is the whole point of creating a share, so put it on the clipboard right away.
      const autoCopied = await copyLink(share.share_uri);
      setCreated({ share, autoCopied });
      setJustCopied(false);
      onShareCreated(share);
      setItems([]);
    } catch (e) {
      setSendError(String(e));
    } finally {
      setCreating(false);
    }
  }

  async function handleReceive() {
    if (!recvTicket.trim() || receiving) return;
    setReceiving(true);
    setRecvResult(null);
    try {
      const files = await api.receiveTicket(recvTicket.trim(), recvPassword.trim() || undefined);
      setRecvResult({ ok: true, text: t.receiveDone.replace("{n}", String(files.length)) });
      setRecvTicket("");
      setRecvPassword("");
    } catch (e) {
      setRecvResult({ ok: false, text: String(e) });
    } finally {
      setReceiving(false);
    }
  }

  const onEnter = (action: () => void) => (e: React.KeyboardEvent) => {
    if (e.key === "Enter" && !e.nativeEvent.isComposing) action();
  };

  const status =
    tab === "send"
      ? sendError
        ? { error: true, text: sendError }
        : {
            error: false,
            text: items.length > 0 ? t.itemsSelected.replace("{n}", String(items.length)) : "",
          }
      : { error: recvResult?.ok === false, text: recvResult?.text ?? "" };

  return (
    <>
      <header className="lt-toolbar" data-scrolled={scrolled} data-tauri-drag-region>
        <div className="lt-column" data-tauri-drag-region>
          <h2 className="lt-title" data-tauri-drag-region>
            {t.transferTitle}
          </h2>
          <Segmented
            value={tab}
            onChange={setTab}
            options={[
              { value: "send", label: t.tabSend },
              { value: "receive", label: t.tabReceive },
            ]}
          />
        </div>
      </header>

      <div className="lt-scroll" onScroll={(e) => setScrolled(e.currentTarget.scrollTop > 0)}>
        <div className="lt-column">
          {tab === "send" ? (
            <>
              {created && (
                <Section>
                  <Group>
                    <Row
                      leading={
                        <span
                          className="flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-white"
                          style={{ background: "var(--ok)" }}
                        >
                          <Check className="h-2.5 w-2.5" strokeWidth={3.5} />
                        </span>
                      }
                      label={created.autoCopied ? t.shareReadyCopied : t.shareReady}
                      description={`${created.share.name} · ${formatBytes(created.share.total_bytes)}`}
                    >
                      <PushButton
                        onClick={async () => {
                          if (!(await copyLink(created.share.share_uri))) return;
                          setJustCopied(true);
                          setTimeout(() => setJustCopied(false), 1600);
                        }}
                      >
                        {justCopied ? t.copied : t.copyLink}
                      </PushButton>
                      <IconButton aria-label={t.removeItem} onClick={() => setCreated(null)}>
                        <X className="h-3.5 w-3.5" />
                      </IconButton>
                    </Row>
                    <div className="lt-row">
                      <span className="lt-mono lt-secondary lt-truncate lt-selectable">
                        {created.share.share_uri}
                      </span>
                    </div>
                  </Group>
                </Section>
              )}

              <Section>
                {items.length === 0 ? (
                  <div className="lt-drop" data-active={dragging || undefined}>
                    <ArrowUpFromLine className="lt-drop-icon" strokeWidth={1.5} />
                    <div className="lt-drop-title">{t.dropTitle}</div>
                    <div className="lt-secondary lt-small">{t.dropSubtitle}</div>
                    <div className="lt-drop-actions">
                      <PushButton onClick={() => pick(false)}>{t.pickFiles}</PushButton>
                      <PushButton onClick={() => pick(true)}>{t.pickFolder}</PushButton>
                    </div>
                  </div>
                ) : (
                  <Group active={dragging}>
                    <div className="lt-filelist">
                      {items.map((item) => {
                        const Icon = item.folder ? Folder : File;
                        return (
                          <Row
                            key={item.path}
                            leading={
                              <Icon className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.5} />
                            }
                            label={
                              <span className="lt-file-name">
                                <span>{baseName(item.path)}</span>
                                <span className="lt-small lt-secondary lt-truncate">
                                  {parentDir(item.path)}
                                </span>
                              </span>
                            }
                          >
                            <IconButton
                              aria-label={t.removeItem}
                              title={t.removeItem}
                              onClick={() =>
                                setItems((prev) => prev.filter((i) => i.path !== item.path))
                              }
                            >
                              <X className="h-3.5 w-3.5" />
                            </IconButton>
                          </Row>
                        );
                      })}
                    </div>
                    <div className="lt-row">
                      <PushButton onClick={() => pick(false)}>{t.addFiles}</PushButton>
                      <PushButton onClick={() => pick(true)}>{t.addFolder}</PushButton>
                    </div>
                  </Group>
                )}
              </Section>

              <Section title={t.methodTitle}>
                <Group>
                  <Row
                    role="radio"
                    aria-checked={!viaOpenList}
                    onClick={() => setMode("p2p_seeding")}
                    leading={<RadioDot checked={!viaOpenList} />}
                    label={t.methodDirect}
                    description={t.methodDirectDesc}
                  />
                  <Row
                    role="radio"
                    aria-checked={viaOpenList}
                    onClick={() => setMode("open_list_archive")}
                    leading={<RadioDot checked={viaOpenList} />}
                    label={t.methodOpenList}
                    description={t.methodOpenListDesc}
                  />
                  {viaOpenList && (
                    <Row indent label={t.encryptUpload} description={t.encryptUploadDesc}>
                      <Toggle
                        label={t.encryptUpload}
                        checked={encryption === "e2ee"}
                        onChange={(on) => setEncryption(on ? "e2ee" : "plain_direct")}
                      />
                    </Row>
                  )}
                </Group>
              </Section>

              <Section title={t.limitsTitle} note={viaOpenList ? t.limitsOpenListNote : undefined}>
                <Group>
                  {!viaOpenList && (
                    <Row label={t.limitPassword}>
                      <Field
                        type="password"
                        style={{ width: 180 }}
                        placeholder={t.limitPasswordPlaceholder}
                        value={password}
                        onChange={(e) => setPassword(e.target.value)}
                      />
                    </Row>
                  )}
                  <Row label={t.limitExpiry}>
                    <Select
                      aria-label={t.limitExpiry}
                      value={ttlHours}
                      onChange={(e) => setTtlHours(e.target.value)}
                    >
                      <option value="1">{t.expiry1h}</option>
                      <option value="24">{t.expiry24h}</option>
                      <option value="168">{t.expiry7d}</option>
                      <option value="720">{t.expiry30d}</option>
                      <option value="">{t.expiryNever}</option>
                    </Select>
                  </Row>
                  {!viaOpenList && (
                    <>
                      <Row label={t.limitDownloads}>
                        <Field
                          type="number"
                          min={1}
                          style={{ width: 96 }}
                          placeholder={t.limitDownloadsPlaceholder}
                          value={burnAfterRead ? "1" : maxDownloads}
                          disabled={burnAfterRead}
                          onChange={(e) => setMaxDownloads(e.target.value)}
                        />
                      </Row>
                      <Row label={t.limitBurn} description={t.limitBurnDesc}>
                        <Toggle
                          label={t.limitBurn}
                          checked={burnAfterRead}
                          onChange={setBurnAfterRead}
                        />
                      </Row>
                    </>
                  )}
                </Group>
              </Section>
            </>
          ) : (
            <Section note={t.receiveSavedTo.replace("{dir}", downloadDir)}>
              <Group>
                <Row label={t.receiveLink}>
                  <Field
                    autoFocus
                    style={{ width: 380 }}
                    placeholder={t.receiveLinkPlaceholder}
                    value={recvTicket}
                    onChange={(e) => setRecvTicket(e.target.value)}
                    onKeyDown={onEnter(handleReceive)}
                  />
                </Row>
                <Row label={t.limitPassword}>
                  <Field
                    type="password"
                    style={{ width: 180 }}
                    placeholder={t.receivePasswordPlaceholder}
                    value={recvPassword}
                    onChange={(e) => setRecvPassword(e.target.value)}
                    onKeyDown={onEnter(handleReceive)}
                  />
                </Row>
              </Group>
            </Section>
          )}
        </div>
      </div>

      <footer className="lt-bottombar">
        <div className="lt-column">
          <span
            className="lt-small lt-truncate"
            style={{ color: status.error ? "var(--danger)" : "var(--label-2)" }}
          >
            {status.text}
          </span>
          {tab === "send" ? (
            <PushButton
              variant="primary"
              size="lg"
              disabled={items.length === 0 || creating}
              onClick={handleCreate}
            >
              {creating ? t.creatingShare : t.createShare}
            </PushButton>
          ) : (
            <PushButton
              variant="primary"
              size="lg"
              disabled={!recvTicket.trim() || receiving}
              onClick={handleReceive}
            >
              {receiving ? t.receiving : t.receiveBtn}
            </PushButton>
          )}
        </div>
      </footer>
    </>
  );
}
