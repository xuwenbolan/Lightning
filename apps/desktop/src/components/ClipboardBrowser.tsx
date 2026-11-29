// Search-first clipboard history, Raycast-style: type to filter, ↑↓ to move, ↩ to copy.
// Used full-size on the Clipboard page (with a preview pane) and compact in the tray popup.
//
// Keyboard focus never leaves the search field: the list is driven from it (the combobox
// pattern), and a click on a row selects without taking focus, so mouse and keys can be mixed.
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { AlignLeft, Clipboard, File, Image, Link2, Pin, Search } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { Action, EmptyState, SearchField, StatusText } from "@/components/ui/primitives";
import { copyText } from "@/lib/copy";
import { toProblem, type Problem } from "@/lib/errors";
import { useLatest } from "@/lib/hooks";
import { dictionaries, plural, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { relativeTime } from "@/lib/present";
import { api, type ClipboardItem } from "@/lib/tauri";
import { formatBytes, isImeEnter, isMod, keyLabel, shortcut } from "@/lib/utils";
import type { CoreData } from "@/state/core-data";

const isUrl = (text: string) => /^[a-z][a-z0-9+.-]*:\/\/\S+$/i.test(text.trim());

/** How long a deleted entry can be brought back before it is removed for good. */
const UNDO_MS = 5000;
/** The preview pane shows this much of an entry; copying always takes all of it. */
const PREVIEW_CHARS = 20_000;

function itemIcon(item: ClipboardItem) {
  if (item.kind === "image_png") return Image;
  if (item.kind === "file_ref") return File;
  return item.text && isUrl(item.text) ? Link2 : AlignLeft;
}

function itemTitle(t: Dictionary, item: ClipboardItem): string {
  if (item.text) return item.text.trim().split("\n")[0].slice(0, 400) || item.text.slice(0, 400);
  return item.file_name ?? itemKind(t, item);
}

function itemKind(t: Dictionary, item: ClipboardItem): string {
  if (item.kind === "image_png") return t.clipboardKindImage;
  if (item.kind === "file_ref") return t.clipboardKindFile;
  return item.text && isUrl(item.text) ? t.clipboardKindLink : t.clipboardKindText;
}

/** What the action bar says about the last action: a confirmation, or why it failed. */
type Flash = { text: string; failed?: boolean } | { problem: Problem };

export function ClipboardBrowser({
  locale,
  items,
  data,
  compact,
  onCopied,
  resetKey = 0,
}: {
  locale: SupportedLocale;
  items: ClipboardItem[];
  data: Pick<CoreData, "clipboardPinned" | "clipboardRemoved" | "refreshClipboard">;
  /** Tray popup: no preview pane and no "send typed text" action; Pin and Delete show no key
   * hints there (the keys work). */
  compact?: boolean;
  onCopied?: () => void;
  /** Changes when the popup is shown again: start over with an empty search. */
  resetKey?: number;
}) {
  const t = dictionaries[locale];
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [flash, setFlash] = useState<Flash | null>(null);
  /** Deleted, but still within the time it can be undone: hidden from the list, not yet gone. */
  const [trashed, setTrashed] = useState<ClipboardItem | null>(null);
  /** A pinned entry the user asked to delete; it takes a second, explicit step. */
  const [confirmingId, setConfirmingId] = useState<string | null>(null);
  /** The user asked to clear the history; it takes a second, explicit step. */
  const [clearing, setClearing] = useState(false);
  const searchRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const listId = useId();
  const optionId = (id: string) => `${listId}-${id}`;

  // Pinned first, then newest first (the core returns them in that order already).
  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return items.filter(
      (i) =>
        i.id !== trashed?.id &&
        [i.text, i.file_name, i.source_device_name].some((v) => v?.toLowerCase().includes(q)),
    );
  }, [items, query, trashed]);

  const selected = filtered.find((i) => i.id === selectedId) ?? filtered[0] ?? null;
  const confirming = confirmingId !== null && confirmingId === selected?.id;
  /** Clearing deletes what is not pinned; with nothing of that kind there is nothing to do. */
  const clearable = items.some((i) => !i.pinned);

  useEffect(() => {
    listRef.current
      ?.querySelector(`[data-id="${selected?.id}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [selected?.id]);

  useEffect(() => {
    if (resetKey === 0) return;
    setQuery("");
    setSelectedId(null);
    setConfirmingId(null);
    setClearing(false);
    setFlash(null);
    searchRef.current?.focus();
  }, [resetKey]);

  const flashTimer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(flashTimer.current), []);
  function notify(next: Flash) {
    setFlash(next);
    window.clearTimeout(flashTimer.current);
    // A failure stays until the next message; a confirmation is gone after a moment.
    const failure = "problem" in next || next.failed;
    if (!failure) flashTimer.current = window.setTimeout(() => setFlash(null), 1600);
  }

  async function copy(item: ClipboardItem | null) {
    if (!item?.text) return;
    // An entry of the history itself: recording it again is harmless, so the web APIs may
    // stand in when the native write fails.
    if (await copyText(item.text, { sensitive: false })) {
      notify({ text: t.copied });
      onCopied?.();
    } else {
      notify({ text: t.copyFailed, failed: true });
    }
  }

  async function togglePin(item: ClipboardItem | null) {
    if (!item) return;
    try {
      await api.setClipboardPinned(item.id, !item.pinned);
      data.clipboardPinned(item.id, !item.pinned);
    } catch (error) {
      notify({ problem: toProblem(error) });
    }
  }

  // Deleting is deferred for a few seconds so it can be undone: the entry leaves the list at
  // once and the core is told when the time is up, or when the list goes away first.
  const undoTimer = useRef<number | undefined>(undefined);
  const finishDelete = useLatest(async (item: ClipboardItem) => {
    try {
      await api.deleteClipboard(item.id);
      data.clipboardRemoved(item.id);
    } catch (error) {
      notify({ problem: toProblem(error) });
    }
  });
  const trashedRef = useLatest(trashed);
  function flushTrash() {
    window.clearTimeout(undoTimer.current);
    const item = trashedRef.current;
    if (!item) return;
    trashedRef.current = null;
    setTrashed(null);
    void finishDelete.current(item);
  }
  const flush = useLatest(flushTrash);
  useEffect(() => {
    const now = () => flush.current();
    const whenHidden = () => document.visibilityState === "hidden" && now();
    // Leaving the page, hiding the window or quitting must not bring the entry back.
    window.addEventListener("pagehide", now);
    document.addEventListener("visibilitychange", whenHidden);
    return () => {
      window.removeEventListener("pagehide", now);
      document.removeEventListener("visibilitychange", whenHidden);
      now();
    };
  }, [flush]);

  function remove(item: ClipboardItem | null) {
    if (!item) return;
    if (item.pinned && confirmingId !== item.id) {
      setConfirmingId(item.id);
      return;
    }
    setConfirmingId(null);
    flushTrash();
    const idx = filtered.findIndex((i) => i.id === item.id);
    setSelectedId(filtered[idx + 1]?.id ?? filtered[idx - 1]?.id ?? null);
    setFlash(null);
    trashedRef.current = item;
    setTrashed(item);
    undoTimer.current = window.setTimeout(flushTrash, UNDO_MS);
  }

  function startClear() {
    setConfirmingId(null);
    if (!clearable) {
      notify({ text: t.clipboardNothingToClear });
      return;
    }
    setFlash(null);
    setClearing(true);
    // The keys answer the question (↩ / Esc), also after a click on the button.
    searchRef.current?.focus();
  }

  async function confirmClear() {
    setClearing(false);
    // An entry waiting to be deleted goes now; the clear would take it anyway unless pinned.
    flushTrash();
    try {
      const cleared = await api.clearClipboardHistory();
      setSelectedId(null);
      notify({ text: plural(locale, t.clipboardCleared, cleared.length) });
      await data.refreshClipboard();
    } catch (error) {
      notify({ problem: toProblem(error) });
    }
  }

  function undoDelete() {
    if (!trashed) return;
    window.clearTimeout(undoTimer.current);
    trashedRef.current = null;
    setTrashed(null);
    setSelectedId(trashed.id);
  }

  async function shareTyped() {
    const text = query.trim();
    if (!text) return;
    try {
      // The new entry arrives as a `clipboard_received` event; `null` means it was already
      // the latest entry, so the list is as it should be.
      await api.pushLocalClipboard(text);
      setQuery("");
      notify({ text: t.clipboardShared });
    } catch (error) {
      notify({ problem: toProblem(error) });
    }
  }

  function onKeyDown(e: React.KeyboardEvent) {
    if (e.nativeEvent.isComposing) return;
    if (clearing) {
      if (e.key === "Enter" && !isImeEnter(e)) {
        e.preventDefault();
        void confirmClear();
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setClearing(false);
        return;
      }
      // Any other key (typing, moving) leaves the question unanswered: it goes away.
      if (!["Shift", "Meta", "Control", "Alt"].includes(e.key)) setClearing(false);
    }
    const idx = selected ? filtered.findIndex((i) => i.id === selected.id) : -1;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const next =
        filtered[
          Math.min(filtered.length - 1, Math.max(0, idx + (e.key === "ArrowDown" ? 1 : -1)))
        ];
      if (next) setSelectedId(next.id);
      setConfirmingId(null);
    } else if (e.key === "Enter") {
      if (isImeEnter(e)) return;
      e.preventDefault();
      if (isMod(e)) {
        if (!compact) void shareTyped();
      } else if (confirming) {
        remove(selected);
      } else {
        void copy(selected);
      }
    } else if (isMod(e) && e.key.toLowerCase() === "p") {
      e.preventDefault();
      void togglePin(selected);
    } else if (isMod(e) && e.shiftKey && e.key === "Backspace") {
      // ⇧⌘⌫ / Ctrl+Shift+Backspace: clear the history (asks first).
      if (query !== "") return;
      e.preventDefault();
      startClear();
    } else if (isMod(e) && e.key === "Backspace") {
      // In a field with text this chord edits the text (delete to the start of the line): it
      // deletes an entry only when there is nothing to edit.
      if (query !== "") return;
      e.preventDefault();
      remove(selected);
    } else if (isMod(e) && e.key.toLowerCase() === "z" && trashed && query === "") {
      e.preventDefault();
      undoDelete();
    } else if (e.key === "Escape" && confirming) {
      e.preventDefault();
      e.stopPropagation();
      setConfirmingId(null);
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
      {filtered.length === 0 && (
        <EmptyState
          icon={items.length === 0 ? Clipboard : Search}
          title={items.length === 0 ? t.clipboardEmpty : t.clipboardNoMatch}
          description={items.length === 0 ? t.clipboardEmptyDesc : undefined}
        />
      )}
      {/* Always in the tree: the search field refers to it by id. */}
      <div id={listId} role="listbox" aria-label={t.clipboardTitle}>
        {filtered.map((item) => {
          const Icon = itemIcon(item);
          return (
            <div
              key={item.id}
              id={optionId(item.id)}
              data-id={item.id}
              role="option"
              aria-selected={item.id === selected?.id}
              className="lt-list-item"
              // Keep focus in the search field, so the keys keep working after a click.
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                setSelectedId(item.id);
                setConfirmingId(null);
                setClearing(false);
              }}
              onDoubleClick={() => copy(item)}
            >
              <Icon strokeWidth={1.75} aria-hidden />
              <div className="lt-list-item-main">
                <div className="lt-truncate">{itemTitle(t, item)}</div>
                <div className="lt-list-item-sub">
                  <span className="lt-truncate">
                    {item.source_device_name} · {relativeTime(locale, item.created_at)}
                  </span>
                </div>
              </div>
              {item.kind === "image_png" && item.image_b64 && (
                <img
                  className="lt-clip-thumb"
                  src={`data:image/png;base64,${item.image_b64}`}
                  alt=""
                  draggable={false}
                  loading="lazy"
                  decoding="async"
                />
              )}
              {item.pinned && <Pin className="lt-pin" aria-label={t.clipboardPinned} />}
            </div>
          );
        })}
      </div>
    </div>
  );

  let status: React.ReactNode;
  if (clearing) {
    status = <StatusText>{t.clipboardConfirmClear}</StatusText>;
  } else if (confirming) {
    status = <StatusText>{t.clipboardDeletePinned}</StatusText>;
  } else if (flash && "problem" in flash) {
    status = <ErrorText t={t} problem={flash.problem} />;
  } else if (flash) {
    status = <StatusText tone={flash.failed ? "danger" : undefined}>{flash.text}</StatusText>;
  } else if (trashed) {
    status = <StatusText>{t.clipboardDeleted}</StatusText>;
  } else {
    status = <span className="lt-truncate">{plural(locale, t.clipboardCount, items.length)}</span>;
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={onKeyDown}>
      <div className={compact ? "flex px-3 pb-2 pt-3" : "flex px-7 pb-3"}>
        <SearchField
          ref={searchRef}
          autoFocus
          icon={<Search aria-hidden />}
          role="combobox"
          aria-label={compact ? t.clipboardSearch : t.clipboardSearchOrType}
          aria-expanded
          aria-controls={listId}
          aria-autocomplete="list"
          aria-activedescendant={selected ? optionId(selected.id) : undefined}
          placeholder={compact ? t.clipboardSearch : t.clipboardSearchOrType}
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setConfirmingId(null);
            setClearing(false);
          }}
        />
      </div>

      {compact ? (
        list
      ) : (
        <div className="lt-split">
          {list}
          <div className="lt-split-detail">
            {selected && <Preview t={t} locale={locale} item={selected} />}
          </div>
        </div>
      )}

      <div className="lt-actionbar">
        {status}
        <div className="lt-actionbar-actions">
          {clearing ? (
            <>
              <Action
                label={t.cancel}
                keys={keyLabel("Escape")}
                onClick={() => setClearing(false)}
              />
              <Action
                label={t.clipboardClearConfirm}
                keys={keyLabel("Enter")}
                data-tone="danger"
                onClick={() => void confirmClear()}
              />
            </>
          ) : confirming ? (
            <>
              <Action
                label={t.cancel}
                keys={keyLabel("Escape")}
                onClick={() => setConfirmingId(null)}
              />
              <Action
                label={t.clipboardDelete}
                keys={keyLabel("Enter")}
                data-tone="danger"
                onClick={() => remove(selected)}
              />
            </>
          ) : (
            <>
              {trashed && !flash && (
                <Action
                  label={t.undo}
                  keys={query === "" ? shortcut("Z") : undefined}
                  onClick={undoDelete}
                />
              )}
              {!compact && query.trim() && (
                <Action
                  label={t.clipboardShareTyped}
                  keys={shortcut("Enter")}
                  onClick={shareTyped}
                />
              )}
              {/* The popup is narrow: there Clear, Pin and Delete show no key hints (the keys
                  work), and Clear goes by its short name. */}
              <Action
                label={compact ? t.clipboardClearShort : t.clipboardClear}
                title={t.clipboardClear}
                keys={compact || query !== "" ? undefined : shortcut("Backspace", { shift: true })}
                disabled={!clearable}
                onClick={startClear}
              />
              <Action
                label={selected?.pinned ? t.clipboardUnpin : t.clipboardPin}
                keys={compact ? undefined : shortcut("P")}
                disabled={!selected}
                onClick={() => togglePin(selected)}
              />
              <Action
                label={t.clipboardDelete}
                // With text in the field the chord edits the text; the button still deletes.
                keys={compact || query !== "" ? undefined : shortcut("Backspace")}
                disabled={!selected}
                onClick={() => remove(selected)}
              />
              <Action
                label={t.clipboardCopy}
                keys={keyLabel("Enter")}
                disabled={!selected?.text}
                onClick={() => copy(selected)}
              />
            </>
          )}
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
  const text = item.text ?? item.file_name ?? "";
  const cut = text.length > PREVIEW_CHARS;
  return (
    <div className="flex flex-col gap-5">
      {item.kind === "image_png" && item.image_b64 ? (
        <img
          src={`data:image/png;base64,${item.image_b64}`}
          alt={item.file_name ?? t.clipboardKindImage}
          className="lt-preview-image"
        />
      ) : (
        <div className="lt-preview lt-selectable">{cut ? text.slice(0, PREVIEW_CHARS) : text}</div>
      )}
      {cut && <p className="lt-note">{t.clipboardPreviewCut}</p>}
      <dl className="lt-meta">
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
