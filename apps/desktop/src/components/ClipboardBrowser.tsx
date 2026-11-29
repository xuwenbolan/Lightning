// Search-first clipboard history, Raycast-style: type to filter, ↑↓ to move, ↩ to copy.
// Used full-size on the Clipboard page (with a preview pane) and compact in the tray popup.
import { useEffect, useMemo, useRef, useState } from "react";
import { AlignLeft, Clipboard, File, Image, Link2, Pin, Search } from "lucide-react";
import { Action, EmptyState, SearchField } from "@/components/ui/primitives";
import { api, type ClipboardItem } from "@/lib/tauri";
import { dictionaries, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { relativeTime } from "@/lib/present";
import { formatBytes, isMod, shortcut } from "@/lib/utils";

const isUrl = (text: string) => /^[a-z][a-z0-9+.-]*:\/\/\S+$/i.test(text.trim());

function itemIcon(item: ClipboardItem) {
  if (item.kind === "image_png") return Image;
  if (item.kind === "file_ref") return File;
  return item.text && isUrl(item.text) ? Link2 : AlignLeft;
}

function itemTitle(t: Dictionary, item: ClipboardItem): string {
  if (item.text) return item.text.trim().split("\n")[0] || item.text;
  if (item.kind === "image_png") return item.file_name ?? t.clipboardImage;
  return item.file_name ?? t.clipboardFile;
}

function itemKind(t: Dictionary, item: ClipboardItem): string {
  if (item.kind === "image_png") return t.clipboardKindImage;
  if (item.kind === "file_ref") return t.clipboardKindFile;
  return item.text && isUrl(item.text) ? t.clipboardKindLink : t.clipboardKindText;
}

export function ClipboardBrowser({
  locale,
  items,
  onRefresh,
  compact,
  onCopied,
}: {
  locale: SupportedLocale;
  items: ClipboardItem[];
  onRefresh: () => void;
  /** Tray popup: no preview pane, no "send typed text" action. */
  compact?: boolean;
  onCopied?: () => void;
}) {
  const t = dictionaries[locale];
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [flash, setFlash] = useState<string | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  // Pinned first, then newest first (the core returns newest first already).
  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    const matches = items.filter((i) =>
      [i.text, i.file_name, i.source_device_name].some((v) => v?.toLowerCase().includes(q)),
    );
    return [...matches.filter((i) => i.pinned), ...matches.filter((i) => !i.pinned)];
  }, [items, query]);

  const selected = filtered.find((i) => i.id === selectedId) ?? filtered[0] ?? null;

  useEffect(() => {
    listRef.current
      ?.querySelector(`[data-id="${selected?.id}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [selected?.id]);

  function notify(text: string) {
    setFlash(text);
    setTimeout(() => setFlash(null), 1400);
  }

  async function copy(item: ClipboardItem | null) {
    if (!item?.text) return;
    await navigator.clipboard.writeText(item.text);
    notify(t.copied);
    onCopied?.();
  }

  async function togglePin(item: ClipboardItem | null) {
    if (!item) return;
    await api.setClipboardPinned(item.id, !item.pinned);
    onRefresh();
  }

  async function remove(item: ClipboardItem | null) {
    if (!item) return;
    const idx = filtered.findIndex((i) => i.id === item.id);
    setSelectedId(filtered[idx + 1]?.id ?? filtered[idx - 1]?.id ?? null);
    await api.deleteClipboard(item.id);
    onRefresh();
  }

  async function shareTyped() {
    const text = query.trim();
    if (!text) return;
    await api.pushLocalClipboard(text);
    setQuery("");
    notify(t.clipboardShared);
    onRefresh();
  }

  function onKeyDown(e: React.KeyboardEvent) {
    if (e.nativeEvent.isComposing) return;
    const idx = selected ? filtered.findIndex((i) => i.id === selected.id) : -1;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const next =
        filtered[
          Math.min(filtered.length - 1, Math.max(0, idx + (e.key === "ArrowDown" ? 1 : -1)))
        ];
      if (next) setSelectedId(next.id);
    } else if (e.key === "Enter" && isMod(e) && !compact) {
      e.preventDefault();
      shareTyped();
    } else if (e.key === "Enter") {
      e.preventDefault();
      copy(selected);
    } else if (isMod(e) && e.key.toLowerCase() === "p") {
      e.preventDefault();
      togglePin(selected);
    } else if (isMod(e) && e.key === "Backspace") {
      e.preventDefault();
      remove(selected);
    }
  }

  // ⌘F focuses the search field from anywhere on the page.
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (isMod(e) && e.key.toLowerCase() === "f") {
        e.preventDefault();
        searchRef.current?.focus();
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const list = (
    <div ref={listRef} className={compact ? "flex-1 overflow-y-auto px-2 pb-2" : "lt-split-list"}>
      {filtered.length === 0 ? (
        <EmptyState
          icon={items.length === 0 ? Clipboard : Search}
          title={items.length === 0 ? t.clipboardEmpty : t.clipboardNoMatch}
          description={items.length === 0 ? t.clipboardEmptyDesc : undefined}
        />
      ) : (
        <div role="listbox" aria-label={t.clipboardTitle}>
          {filtered.map((item) => {
            const Icon = itemIcon(item);
            return (
              <div
                key={item.id}
                data-id={item.id}
                role="option"
                aria-selected={item.id === selected?.id}
                className="lt-list-item"
                onClick={() => setSelectedId(item.id)}
                onDoubleClick={() => copy(item)}
              >
                <Icon strokeWidth={1.75} />
                <div className="lt-list-item-main">
                  <div className="lt-truncate">{itemTitle(t, item)}</div>
                  <div className="lt-list-item-sub">
                    <span className="lt-truncate">
                      {item.source_device_name} · {relativeTime(locale, item.created_at)}
                    </span>
                  </div>
                </div>
                {item.pinned && (
                  <Pin
                    className="h-3 w-3 shrink-0"
                    style={{ color: "var(--label-3)" }}
                    aria-label={t.clipboardPinned}
                  />
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={onKeyDown}>
      <div className={compact ? "flex px-3 pb-2 pt-3" : "flex px-7 pb-3"}>
        <SearchField
          ref={searchRef}
          autoFocus
          icon={<Search />}
          placeholder={compact ? t.clipboardSearch : t.clipboardSearchOrType}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </div>

      {compact ? (
        list
      ) : (
        <div className="lt-split" style={{ borderTop: "var(--hl) solid var(--hair)" }}>
          {list}
          <div className="lt-split-detail" style={{ paddingTop: 18 }}>
            {selected && <Preview t={t} locale={locale} item={selected} />}
          </div>
        </div>
      )}

      <div className="lt-actionbar">
        <span className="lt-truncate">
          {flash ?? t.clipboardCount.replace("{n}", String(items.length))}
        </span>
        <div className="lt-actionbar-actions">
          {!compact && query.trim() && (
            <Action label={t.clipboardShareTyped} keys={shortcut("Enter")} onClick={shareTyped} />
          )}
          <Action
            label={selected?.pinned ? t.clipboardUnpin : t.clipboardPin}
            keys={shortcut("P")}
            disabled={!selected}
            onClick={() => togglePin(selected)}
          />
          {!compact && (
            <Action
              label={t.clipboardDelete}
              keys={shortcut("Backspace")}
              disabled={!selected}
              onClick={() => remove(selected)}
            />
          )}
          <Action
            label={t.clipboardCopy}
            keys="↩"
            disabled={!selected?.text}
            onClick={() => copy(selected)}
          />
        </div>
      </div>
    </div>
  );
}

function Preview({
  t,
  locale,
  item,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  item: ClipboardItem;
}) {
  return (
    <div className="flex flex-col gap-5">
      {item.kind === "image_png" && item.image_b64 ? (
        <img
          src={`data:image/png;base64,${item.image_b64}`}
          alt={item.file_name ?? t.clipboardImage}
          className="max-h-72 max-w-full self-start rounded-md"
          style={{ border: "var(--hl) solid var(--hair)" }}
        />
      ) : (
        <div className="lt-preview lt-selectable">{item.text ?? item.file_name ?? ""}</div>
      )}
      <dl className="lt-meta" style={{ paddingTop: 12, borderTop: "var(--hl) solid var(--hair)" }}>
        <dt>{t.clipboardFrom}</dt>
        <dd>{item.source_device_name}</dd>
        <dt>{t.clipboardCopiedAt}</dt>
        <dd>
          {new Date(item.created_at).toLocaleString(locale, {
            month: "short",
            day: "numeric",
            hour: "2-digit",
            minute: "2-digit",
          })}
        </dd>
        <dt>{t.clipboardType}</dt>
        <dd>{itemKind(t, item)}</dd>
        <dt>{t.clipboardSize}</dt>
        <dd>{formatBytes(item.size_bytes)}</dd>
      </dl>
    </div>
  );
}
