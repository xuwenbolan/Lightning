import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useLatest } from "@/lib/hooks";

export type MenuItem =
  | {
      id: string;
      label: string;
      shortcut?: string;
      danger?: boolean;
      disabled?: boolean;
      onSelect: () => void;
    }
  | "separator";

/** Where a menu opens: under an element (a button, a tile), or at the pointer. */
export type MenuAnchor = { element: HTMLElement } | { element: HTMLElement; x: number; y: number };

/**
 * A pop-up menu (design-w2 8.1): `role="menu"`, ↑/↓, Home/End and type-ahead move between the
 * items, ↩ / Space choose one, Esc and Tab close it, a click elsewhere too. Focus starts on
 * the first item and goes back to the anchor when it closes. It grows from the corner it is
 * anchored to.
 */
export function Menu({
  id,
  anchor,
  items,
  label,
  onClose,
}: {
  id?: string;
  anchor: MenuAnchor;
  items: MenuItem[];
  label: string;
  onClose: () => void;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const close = useLatest(onClose);
  const typed = useRef({ text: "", at: 0 });

  const done = useCallback(
    (refocus: boolean) => {
      close.current();
      if (refocus && anchor.element.isConnected) anchor.element.focus();
    },
    [anchor, close],
  );

  // Place it next to its anchor, inside the window, before it is painted.
  useLayoutEffect(() => {
    const node = menu.current;
    if (!node) return;
    const box = anchor.element.getBoundingClientRect();
    const at = "x" in anchor ? { x: anchor.x, y: anchor.y } : { x: box.left, y: box.bottom + 4 };
    const { width, height } = node.getBoundingClientRect();
    const right = at.x + width > window.innerWidth - 8;
    const below = at.y + height <= window.innerHeight - 8;
    // Under an element that is too far right, the menu lines up with the element's right edge.
    const x = right ? Math.max(8, ("x" in anchor ? at.x : box.right) - width) : at.x;
    const y = below ? at.y : Math.max(8, ("x" in anchor ? at.y : box.top - 4) - height);
    node.style.left = `${x}px`;
    node.style.top = `${y}px`;
    node.dataset.origin = `${below ? "top" : "bottom"}-${right ? "right" : "left"}`;
    node.querySelector<HTMLElement>('[role="menuitem"]:not([aria-disabled="true"])')?.focus();
  }, [anchor]);

  useEffect(() => {
    function onPointer(e: PointerEvent) {
      const target = e.target as Node;
      // A press on the anchor is its own business (a menu button toggles).
      if (!menu.current?.contains(target) && !anchor.element.contains(target)) done(false);
    }
    const onBlur = () => done(false);
    window.addEventListener("pointerdown", onPointer, true);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("pointerdown", onPointer, true);
      window.removeEventListener("blur", onBlur);
    };
  }, [done, anchor]);

  function onKeyDown(e: React.KeyboardEvent) {
    const entries = [
      ...(menu.current?.querySelectorAll<HTMLElement>(
        '[role="menuitem"]:not([aria-disabled="true"])',
      ) ?? []),
    ];
    const at = entries.indexOf(document.activeElement as HTMLElement);
    const move = (index: number) => entries[(index + entries.length) % entries.length]?.focus();
    if (e.key === "ArrowDown") move(at + 1);
    else if (e.key === "ArrowUp") move(at < 0 ? entries.length - 1 : at - 1);
    else if (e.key === "Home") move(0);
    else if (e.key === "End") move(entries.length - 1);
    else if (e.key === "Escape") done(true);
    else if (e.key === "Tab") {
      done(true);
      return;
    } else if (e.key !== " " && e.key.length === 1 && !e.metaKey && !e.ctrlKey && !e.altKey) {
      // Type-ahead: letters typed within a second add up.
      const now = Date.now();
      const text = (now - typed.current.at < 1000 ? typed.current.text : "") + e.key.toLowerCase();
      typed.current = { text, at: now };
      entries.find((item) => item.textContent?.toLowerCase().startsWith(text))?.focus();
    } else return;
    e.preventDefault();
    e.stopPropagation();
  }

  return createPortal(
    <div
      ref={menu}
      id={id}
      className="lt-menu"
      role="menu"
      aria-label={label}
      tabIndex={-1}
      onKeyDown={onKeyDown}
    >
      {items.map((item, i) =>
        item === "separator" ? (
          <div key={`sep-${i}`} className="lt-menu-sep" role="separator" />
        ) : (
          <button
            key={item.id}
            type="button"
            role="menuitem"
            className="lt-menu-item"
            data-danger={item.danger || undefined}
            aria-disabled={item.disabled || undefined}
            aria-keyshortcuts={item.shortcut}
            tabIndex={-1}
            onClick={() => {
              if (item.disabled) return;
              done(true);
              item.onSelect();
            }}
          >
            <span className="lt-truncate">{item.label}</span>
            {item.shortcut && (
              <span className="lt-kbd" aria-hidden>
                {item.shortcut}
              </span>
            )}
          </button>
        ),
      )}
    </div>,
    document.body,
  );
}

/** A button that opens a menu under itself. */
export function MenuButton({
  label,
  items,
  className,
  children,
  ...props
}: Omit<React.ComponentProps<"button">, "onClick"> & { label: string; items: MenuItem[] }) {
  const [anchor, setAnchor] = useState<MenuAnchor | null>(null);
  const menuId = useId();
  return (
    <>
      <button
        type="button"
        className={className}
        aria-haspopup="menu"
        aria-expanded={anchor !== null}
        aria-controls={anchor ? menuId : undefined}
        aria-label={label}
        onClick={(e) => setAnchor(anchor ? null : { element: e.currentTarget })}
        {...props}
      >
        {children}
      </button>
      {anchor && (
        <Menu
          id={menuId}
          anchor={anchor}
          items={items}
          label={label}
          onClose={() => setAnchor(null)}
        />
      )}
    </>
  );
}

/**
 * The same menu as a context menu of `ref`: at the pointer on a right click, under the element
 * on the Menu key or ⇧F10. `open()` opens it from code (a click on a busy tile). Render
 * `menu` somewhere in the component.
 */
export function useContextMenu(
  ref: React.RefObject<HTMLElement | null>,
  items: MenuItem[] | null,
  label: string,
) {
  const [anchor, setAnchor] = useState<MenuAnchor | null>(null);
  const available = items !== null && items.length > 0;
  useEffect(() => {
    const node = ref.current;
    if (!node || !available) return;
    function onContext(e: MouseEvent) {
      e.preventDefault();
      setAnchor({ element: node!, x: e.clientX, y: e.clientY });
    }
    function onKey(e: KeyboardEvent) {
      if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
        e.preventDefault();
        setAnchor({ element: node! });
      }
    }
    node.addEventListener("contextmenu", onContext);
    node.addEventListener("keydown", onKey);
    return () => {
      node.removeEventListener("contextmenu", onContext);
      node.removeEventListener("keydown", onKey);
    };
  }, [ref, available]);
  const open = useCallback(() => {
    if (ref.current) setAnchor({ element: ref.current });
  }, [ref]);
  const menu =
    anchor && available ? (
      <Menu anchor={anchor} items={items} label={label} onClose={() => setAnchor(null)} />
    ) : null;
  return { menu, open, isOpen: anchor !== null };
}
