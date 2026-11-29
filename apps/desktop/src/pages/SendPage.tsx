import { useCallback, useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import {
  ArrowUpFromLine,
  Check,
  ChevronRight,
  Clock,
  KeyRound,
  Loader2,
  Lock,
  Plus,
  Repeat,
  ShieldCheck,
  Unlock,
  X,
} from "lucide-react";
import {
  Field,
  Group,
  IconButton,
  PushButton,
  Row,
  Section,
  SectionHead,
  Segmented,
  Select,
  StatusDot,
  Toggle,
  Toolbar,
} from "@/components/ui/primitives";
import {
  api,
  isTauri,
  type ArchiveEncryption,
  type DevicePresence,
  type ShareMode,
  type ShareRecord,
  type TrustedDevice,
} from "@/lib/tauri";
import { dictionaries, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { canPushTo, deviceStatus, fileIcon, isPhone, platformIcon } from "@/lib/present";
import { formatBytes, isMod, shortcut } from "@/lib/utils";

interface PickedItem {
  path: string;
  folder: boolean;
}

/** Share links only; device codes (`lightning://device/…`) belong to the Devices page. */
const LINK_SCHEME = "lightning://v2/";

const baseName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;
const parentDir = (path: string) => path.replace(/[\\/][^\\/]*[\\/]?$/, "");
// Dropped paths carry no type information; a name without an extension is most likely a folder.
const looksLikeFolder = (path: string) => !/\.[^\\/.]+$/.test(baseName(path));

type DeviceSend = { kind: "sending" } | { kind: "sent" } | { kind: "error"; text: string };

export function SendPage({
  locale,
  downloadDir,
  devices,
  presence,
  onShareCreated,
  onAddDevice,
}: {
  locale: SupportedLocale;
  downloadDir: string;
  devices: TrustedDevice[];
  presence: Record<string, DevicePresence>;
  onShareCreated: () => void;
  onAddDevice: () => void;
}) {
  const t = dictionaries[locale];
  const [tab, setTab] = useState<"send" | "receive">("send");
  const [scrolled, setScrolled] = useState(false);

  const [items, setItems] = useState<PickedItem[]>([]);
  const [dragging, setDragging] = useState(false);
  const [deviceSends, setDeviceSends] = useState<Record<string, DeviceSend>>({});

  const [mode, setMode] = useState<ShareMode>("p2p_seeding");
  const [encryption, setEncryption] = useState<ArchiveEncryption>("e2ee");
  const [password, setPassword] = useState("");
  const [ttlHours, setTtlHours] = useState("24");
  const [maxDownloads, setMaxDownloads] = useState("");
  const [burnAfterRead, setBurnAfterRead] = useState(false);
  const [optionsOpen, setOptionsOpen] = useState(false);
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<{
    share: ShareRecord;
    autoCopied: boolean;
    hasPassword: boolean;
  } | null>(null);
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

  async function pickPaths(folder: boolean): Promise<PickedItem[]> {
    if (!isTauri()) return [];
    const selected = await open({ multiple: !folder, directory: folder });
    if (!selected) return [];
    const list = Array.isArray(selected) ? selected : [selected];
    return list.map((path) => ({ path, folder }));
  }

  async function pick(folder: boolean) {
    addItems(await pickPaths(folder));
  }

  // Keyboard-first: ⌘O / ⇧⌘O add files or a folder, ⌘↩ runs the default action, Esc dismisses
  // the "share ready" banner. A ref keeps the listener stable while reading the latest handlers.
  const keyActions = useRef({ pick, handleCreate, handleReceive, tab, created });
  keyActions.current = { pick, handleCreate, handleReceive, tab, created };
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      const a = keyActions.current;
      if (isMod(e) && !e.altKey && e.key.toLowerCase() === "o") {
        e.preventDefault();
        setTab("send");
        a.pick(e.shiftKey);
      } else if (isMod(e) && e.key === "Enter") {
        e.preventDefault();
        if (a.tab === "send") a.handleCreate();
        else a.handleReceive();
      } else if (e.key === "Escape" && a.created) {
        setCreated(null);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  async function copyLink(uri: string): Promise<boolean> {
    try {
      await navigator.clipboard.writeText(uri);
      return true;
    } catch {
      return false;
    }
  }

  /** AirDrop-style: one click sends to a trusted device. With nothing chosen yet, pick first. */
  async function sendTo(device: TrustedDevice) {
    if (deviceSends[device.id]?.kind === "sending") return;
    let paths = items.map((i) => i.path);
    if (paths.length === 0) {
      paths = (await pickPaths(false)).map((i) => i.path);
      if (paths.length === 0) return;
    }
    setSendError(null);
    setDeviceSends((s) => ({ ...s, [device.id]: { kind: "sending" } }));
    try {
      if (isPhone(device)) {
        // Phones have no P2P node: queue the files for the phone to download from the bridge page.
        await api.queueForPhone(device.id, paths);
      } else {
        await api.sendToDevice(device.id, paths);
        onShareCreated();
      }
      setDeviceSends((s) => ({ ...s, [device.id]: { kind: "sent" } }));
      setItems([]);
      setTimeout(
        () =>
          setDeviceSends((s) => {
            const { [device.id]: _done, ...rest } = s;
            return rest;
          }),
        2500,
      );
    } catch (e) {
      setDeviceSends((s) => ({ ...s, [device.id]: { kind: "error", text: String(e) } }));
      setSendError(String(e));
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
      setCreated({ share, autoCopied, hasPassword: !viaOpenList && !!password.trim() });
      setJustCopied(false);
      onShareCreated();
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

  const expiryLabel: Record<string, string> = {
    "1": t.expiry1h,
    "24": t.expiry24h,
    "168": t.expiry7d,
    "720": t.expiry30d,
  };
  // One-line answer to "who can open this, and for how long?" shown while the options are folded.
  const limitsSummary = [
    !viaOpenList && (password.trim() ? t.limitsSummaryPassword : t.limitsSummaryNoPassword),
    ttlHours ? t.limitsSummaryExpiry.replace("{t}", expiryLabel[ttlHours]) : t.limitsSummaryNever,
    !viaOpenList &&
      (burnAfterRead
        ? t.limitBurn
        : maxDownloads
          ? t.limitsSummaryDownloads.replace("{n}", maxDownloads)
          : t.limitsSummaryUnlimited),
  ]
    .filter(Boolean)
    .join(" · ");

  // Devices that can take files right now come first (online desktops, and phones, whose files
  // wait in a queue); offline desktops after.
  const available = (d: TrustedDevice) => isPhone(d) || (!!presence[d.id]?.online && canPushTo(d));
  const sortedDevices = [...devices].sort(
    (a, b) => Number(available(b)) - Number(available(a)) || a.name.localeCompare(b.name),
  );
  const onlineCount = devices.filter((d) => presence[d.id]?.online).length;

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
    <div className="lt-page">
      <Toolbar title={t.transferTitle} scrolled={scrolled}>
        <Segmented
          value={tab}
          onChange={setTab}
          options={[
            { value: "send", label: t.tabSend },
            { value: "receive", label: t.tabReceive },
          ]}
        />
      </Toolbar>

      <div className="lt-scroll" onScroll={(e) => setScrolled(e.currentTarget.scrollTop > 0)}>
        <div className="lt-column">
          {tab === "send" ? (
            <>
              {created && (
                <Section>
                  <div className="lt-appear">
                    <Group>
                      <Row
                        leading={
                          <span className="lt-ok-badge">
                            <Check className="h-3 w-3" strokeWidth={3} />
                          </span>
                        }
                        label={created.autoCopied ? t.shareReadyCopied : t.shareReady}
                        description={`${created.share.name} · ${formatBytes(created.share.total_bytes)}`}
                      >
                        <IconButton
                          aria-label={t.removeItem}
                          title="Esc"
                          onClick={() => setCreated(null)}
                        >
                          <X className="h-3.5 w-3.5" />
                        </IconButton>
                      </Row>
                      <div
                        className="lt-row"
                        style={{ flexDirection: "column", alignItems: "stretch" }}
                      >
                        <div className="lt-link-field">
                          <span className="lt-mono lt-secondary lt-truncate lt-selectable flex-1">
                            {created.share.share_uri}
                          </span>
                          <PushButton
                            onClick={async () => {
                              if (!(await copyLink(created.share.share_uri))) return;
                              setJustCopied(true);
                              setTimeout(() => setJustCopied(false), 1600);
                            }}
                          >
                            {justCopied ? t.copied : t.copyLink}
                          </PushButton>
                        </div>
                        <ShareFacts
                          share={created.share}
                          hasPassword={created.hasPassword}
                          t={t}
                          locale={locale}
                        />
                      </div>
                    </Group>
                  </div>
                </Section>
              )}

              <Section>
                <SectionHead
                  title={t.myDevices}
                  trailing={
                    devices.length > 0
                      ? t.devicesOnlineCount.replace("{n}", String(onlineCount))
                      : undefined
                  }
                />
                <div className="lt-tiles">
                  {sortedDevices.map((device) => (
                    <DeviceTile
                      key={device.id}
                      t={t}
                      locale={locale}
                      device={device}
                      presence={presence[device.id]}
                      send={deviceSends[device.id]}
                      armed={items.length > 0}
                      onSend={() => sendTo(device)}
                    />
                  ))}
                  <button type="button" className="lt-tile lt-tile-add" onClick={onAddDevice}>
                    <Plus />
                    <span className="lt-tile-name">{t.addDevice}</span>
                    <span className="lt-tile-status">{t.addDeviceHint}</span>
                  </button>
                </div>
              </Section>

              <Section>
                {items.length === 0 ? (
                  <div className="lt-drop" data-active={dragging || undefined}>
                    <ArrowUpFromLine className="lt-drop-icon" strokeWidth={1.5} />
                    <div className="lt-drop-title">{t.dropTitle}</div>
                    <div className="lt-secondary lt-small">{t.dropSubtitle}</div>
                    <div className="lt-drop-actions">
                      <PushButton title={shortcut("O")} onClick={() => pick(false)}>
                        {t.pickFiles}
                      </PushButton>
                      <PushButton title={shortcut("O", { shift: true })} onClick={() => pick(true)}>
                        {t.pickFolder}
                      </PushButton>
                    </div>
                  </div>
                ) : (
                  <Group active={dragging}>
                    <div className="lt-filelist">
                      {items.map((item) => {
                        const Icon = fileIcon(item.path, item.folder);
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
                    <div className="lt-row" style={{ gap: 2, paddingLeft: 6 }}>
                      <button
                        type="button"
                        className="lt-link"
                        title={shortcut("O")}
                        onClick={() => pick(false)}
                      >
                        <Plus strokeWidth={2} />
                        {t.addFilesShort}
                        <span className="lt-kbd">{shortcut("O")}</span>
                      </button>
                      <button
                        type="button"
                        className="lt-link"
                        title={shortcut("O", { shift: true })}
                        onClick={() => pick(true)}
                      >
                        <Plus strokeWidth={2} />
                        {t.addFolderShort}
                        <span className="lt-kbd">{shortcut("O", { shift: true })}</span>
                      </button>
                    </div>
                  </Group>
                )}
              </Section>

              <Section>
                <SectionHead title={t.linkTitle} trailing={t.linkSubtitle} />
                <Segmented
                  value={viaOpenList ? "open_list_archive" : "p2p_seeding"}
                  onChange={(v) => setMode(v as ShareMode)}
                  options={[
                    { value: "p2p_seeding", label: t.methodDirect },
                    { value: "open_list_archive", label: t.methodOpenList },
                  ]}
                />
                <p className="lt-note" style={{ paddingTop: 6 }}>
                  {viaOpenList ? t.methodOpenListDesc : t.methodDirectDesc}
                </p>

                <div className="lt-inline-bar">
                  <span className="lt-facts">
                    {viaOpenList && encryption === "plain_direct" ? (
                      <span className="lt-fact">
                        <Unlock strokeWidth={2} />
                        {t.factPlain}
                      </span>
                    ) : (
                      <span className="lt-fact" data-tone="tint">
                        <ShieldCheck strokeWidth={2} />
                        {t.factEncrypted}
                      </span>
                    )}
                    {!optionsOpen && <span className="lt-fact">{limitsSummary}</span>}
                  </span>
                  <button
                    type="button"
                    className="lt-link"
                    aria-expanded={optionsOpen}
                    onClick={() => setOptionsOpen((o) => !o)}
                  >
                    {t.shareOptions}
                    <ChevronRight className="lt-chevron" strokeWidth={2.25} />
                  </button>
                </div>

                {optionsOpen && (
                  <div className="lt-appear" style={{ paddingTop: 10 }}>
                    <Group>
                      {viaOpenList && (
                        <Row label={t.encryptUpload} description={t.encryptUploadDesc}>
                          <Toggle
                            label={t.encryptUpload}
                            checked={encryption === "e2ee"}
                            onChange={(on) => setEncryption(on ? "e2ee" : "plain_direct")}
                          />
                        </Row>
                      )}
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
                    {viaOpenList && <p className="lt-note">{t.limitsOpenListNote}</p>}
                  </div>
                )}
              </Section>
            </>
          ) : (
            <Section
              note={
                <>
                  {t.receiveSavedTo.replace("{dir}", downloadDir)}
                  <br />
                  {t.receivePasteHint.replace("{k}", shortcut("V"))}
                </>
              }
            >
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
              title={shortcut("Enter")}
              disabled={items.length === 0 || creating}
              onClick={handleCreate}
            >
              {creating ? t.creatingShare : t.createLink}
              <span className="lt-kbd">{shortcut("Enter")}</span>
            </PushButton>
          ) : (
            <PushButton
              variant="primary"
              size="lg"
              title={shortcut("Enter")}
              disabled={!recvTicket.trim() || receiving}
              onClick={handleReceive}
            >
              {receiving ? t.receiving : t.receiveBtn}
              <span className="lt-kbd">{shortcut("Enter")}</span>
            </PushButton>
          )}
        </div>
      </footer>
    </div>
  );
}

function DeviceTile({
  t,
  locale,
  device,
  presence,
  send,
  armed,
  onSend,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  device: TrustedDevice;
  presence: DevicePresence | undefined;
  send: DeviceSend | undefined;
  armed: boolean;
  onSend: () => void;
}) {
  const Icon = platformIcon(device.platform);
  const phone = isPhone(device);
  // A phone's files are queued, so it can always take them; a desktop must be online.
  const ready = phone || (canPushTo(device) && !!presence?.online);
  const st = deviceStatus(t, locale, device, presence);

  let statusLine: React.ReactNode = (
    <>
      <StatusDot tone={st.tone} />
      <span className="lt-truncate">{st.text}</span>
    </>
  );
  if (send?.kind === "sending") {
    statusLine = (
      <>
        <Loader2 className="lt-spin" />
        {t.deviceSending}
      </>
    );
  } else if (send?.kind === "sent") {
    statusLine = (
      <span style={{ color: "var(--ok)" }} className="inline-flex items-center gap-1">
        <Check strokeWidth={2.5} />
        {phone ? t.deviceQueued : t.deviceSent}
      </span>
    );
  } else if (send?.kind === "error") {
    statusLine = <span className="lt-danger-text lt-truncate">{t.deviceSendFailed}</span>;
  }

  const title = phone
    ? t.devicePhoneQueueHint.replace("{name}", device.name)
    : !ready
      ? t.deviceOfflineHint
      : t.deviceSendHint.replace("{name}", device.name);

  return (
    <button
      type="button"
      className="lt-tile"
      disabled={!ready}
      data-armed={armed && ready}
      title={send?.kind === "error" ? send.text : title}
      onClick={onSend}
    >
      <Icon />
      <span className="lt-tile-name lt-truncate">{device.name}</span>
      <span className="lt-tile-status">{statusLine}</span>
    </button>
  );
}

/** The security state of a share, spelled out: transport, protection, lifetime, download budget. */
function ShareFacts({
  share,
  hasPassword,
  t,
  locale,
}: {
  share: ShareRecord;
  hasPassword: boolean;
  t: Dictionary;
  locale: SupportedLocale;
}) {
  const viaOpenList = share.mode === "open_list_archive";
  const expires = share.policy.expires_at
    ? new Date(share.policy.expires_at).toLocaleString(locale, {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      })
    : null;
  return (
    <div className="lt-facts" style={{ paddingTop: 8 }}>
      <span className="lt-fact">{viaOpenList ? t.methodOpenList : t.methodDirect}</span>
      {viaOpenList ? (
        share.encryption === "e2ee" ? (
          <span className="lt-fact" data-tone="tint">
            <Lock strokeWidth={2} />
            {t.factEncrypted}
          </span>
        ) : (
          <span className="lt-fact">
            <Unlock strokeWidth={2} />
            {t.factPlain}
          </span>
        )
      ) : (
        <span className="lt-fact" data-tone={hasPassword ? "tint" : undefined}>
          <KeyRound strokeWidth={2} />
          {hasPassword ? t.limitsSummaryPassword : t.limitsSummaryNoPassword}
        </span>
      )}
      <span className="lt-fact">
        <Clock strokeWidth={2} />
        {expires ? t.factExpiresAt.replace("{t}", expires) : t.limitsSummaryNever}
      </span>
      {!viaOpenList && (
        <span className="lt-fact">
          <Repeat strokeWidth={2} />
          {share.policy.burn_after_read
            ? t.factOneTime
            : share.policy.max_downloads
              ? t.limitsSummaryDownloads.replace("{n}", String(share.policy.max_downloads))
              : t.limitsSummaryUnlimited}
        </span>
      )}
    </div>
  );
}
