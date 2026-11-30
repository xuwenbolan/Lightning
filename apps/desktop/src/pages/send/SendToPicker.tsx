import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Search } from "lucide-react";
import { Avatar } from "@/components/ui/Avatar";
import { IconTile, SearchField } from "@/components/ui/primitives";
import { fmt, type Dictionary } from "@/lib/i18n";
import { platformIcon } from "@/lib/present";
import { isImeEnter } from "@/lib/utils";
import { filterTargets, targetDropKey, targetName, type SendTarget } from "@/state/requests-model";

/**
 * "More…": every device and person in one searchable list, the most recent first, anchored
 * to the tile that opened it (design-w2 4.3). Typing filters, ↑/↓ move, ↩ sends, Esc closes
 * and hands focus back to the tile.
 */
export function SendToPicker({
  t,
  anchor,
  targets,
  onPick,
  onClose,
}: {
  t: Dictionary;
  anchor: HTMLElement;
  targets: readonly SendTarget[];
  onPick: (target: SendTarget) => void;
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const box = useRef<HTMLDivElement>(null);
  const field = useRef<HTMLInputElement>(null);
  const listId = useId();
  const shown = filterTargets(targets, query);
  const current = shown[Math.min(active, shown.length - 1)];

  const close = () => {
    onClose();
    if (anchor.isConnected) anchor.focus();
  };

  useLayoutEffect(() => {
    const node = box.current;
    if (!node) return;
    const at = anchor.getBoundingClientRect();
    const { width, height } = node.getBoundingClientRect();
    const left = Math.min(Math.max(8, at.left), window.innerWidth - width - 8);
    const below = at.bottom + 4 + height <= window.innerHeight - 8;
    node.style.left = `${left}px`;
    node.style.top = `${below ? at.bottom + 4 : Math.max(8, at.top - 4 - height)}px`;
    node.dataset.origin = below ? "top-left" : "bottom-left";
    field.current?.focus();
  }, [anchor]);

  useEffect(() => {
    function onPointer(e: PointerEvent) {
      const target = e.target as Node;
      if (!box.current?.contains(target) && !anchor.contains(target)) onClose();
    }
    window.addEventListener("pointerdown", onPointer, true);
    return () => window.removeEventListener("pointerdown", onPointer, true);
  }, [anchor, onClose]);

  function onKeyDown(e: React.KeyboardEvent) {
    if (e.key === "ArrowDown") setActive((i) => Math.min(i + 1, shown.length - 1));
    else if (e.key === "ArrowUp") setActive((i) => Math.max(i - 1, 0));
    else if (e.key === "Enter" && !isImeEnter(e)) {
      if (current) onPick(current);
    } else if (e.key === "Escape" && !e.nativeEvent.isComposing) close();
    else return;
    e.preventDefault();
    e.stopPropagation();
  }

  const mixed = new Set(targets.map((target) => target.kind)).size > 1;
  const optionId = (target: SendTarget) => `${listId}-${targetDropKey(target)}`;

  return createPortal(
    <div
      ref={box}
      className="lt-picker"
      role="dialog"
      aria-label={t.pickerLabel}
      onKeyDown={onKeyDown}
    >
      <SearchField
        ref={field}
        icon={<Search aria-hidden />}
        placeholder={t.pickerSearch}
        aria-label={t.pickerSearch}
        role="combobox"
        aria-expanded
        aria-controls={listId}
        aria-activedescendant={current ? optionId(current) : undefined}
        value={query}
        onChange={(e) => {
          setQuery(e.currentTarget.value);
          setActive(0);
        }}
      />
      <div id={listId} className="lt-picker-list" role="listbox" aria-label={t.pickerLabel}>
        {shown.length === 0 ? (
          <div className="lt-picker-empty lt-secondary">{fmt(t.pickerEmpty, { q: query.trim() })}</div>
        ) : (
          shown.map((target) => (
            <div
              key={targetDropKey(target)}
              id={optionId(target)}
              role="option"
              aria-selected={target === current}
              className="lt-picker-option"
              data-drop-target={targetDropKey(target)}
              onPointerMove={() => setActive(shown.indexOf(target))}
              onClick={() => onPick(target)}
            >
              {target.kind === "person" ? (
                <Avatar name={target.contact.name} size={24} />
              ) : (
                <IconTile icon={platformIcon(target.device.platform)} />
              )}
              <span className="lt-truncate">{targetName(target)}</span>
              {/* Said only where devices and people are in the same list. */}
              {mixed && (
                <span className="lt-secondary lt-small">
                  {target.kind === "person" ? t.pickerPerson : t.pickerYourDevice}
                </span>
              )}
            </div>
          ))
        )}
      </div>
    </div>,
    document.body,
  );
}
