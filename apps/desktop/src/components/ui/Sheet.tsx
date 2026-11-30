import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { IconButton } from "@/components/ui/primitives";
import { useLatest } from "@/lib/hooks";

// Whether the last thing the user did was a key press: a sheet opened from the keyboard
// appears at once, one opened with the pointer animates in (used when `instant` is not given).
let lastInputWasKey = false;
if (typeof window !== "undefined") {
  window.addEventListener("keydown", () => (lastInputWasKey = true), true);
  window.addEventListener("pointerdown", () => (lastInputWasKey = false), true);
}

/** How long the exit takes; matches `--dur-exit`. */
const EXIT_MS = 150;

/**
 * A modal sheet over the window (design-w2 8.1). Built on `<dialog>.showModal()`, so the page
 * behind it is inert and focus stays inside without any code of ours. Esc and the ✕ close it,
 * a click on the backdrop too unless `dismissable` is false; focus goes back to whatever had it
 * when it opened. Opened from the keyboard (`instant`) it appears at once; from the pointer it
 * fades and grows from 98 %.
 */
export function Sheet({
  open,
  onClose,
  title,
  description,
  width = "md",
  initialFocus,
  dismissable = true,
  instant,
  closeLabel,
  closeButton = true,
  footer,
  children,
}: {
  open: boolean;
  onClose: () => void;
  title: React.ReactNode;
  description?: React.ReactNode;
  width?: "sm" | "md" | "lg";
  initialFocus?: React.RefObject<HTMLElement | null>;
  dismissable?: boolean;
  /** Opened by a key press: no entrance animation. Left out, the last input decides. */
  instant?: boolean;
  /** Accessible name of the ✕ button. */
  closeLabel: string;
  /** False when the footer has its own way out (Cancel, Not Now, Done): no ✕; Esc still closes. */
  closeButton?: boolean;
  footer?: React.ReactNode;
  children?: React.ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const titleId = useId();
  const descId = useId();
  // Mounted from the moment it opens until its exit has played.
  const [mounted, setMounted] = useState(open);
  const [closing, setClosing] = useState(false);
  const close = useLatest(onClose);
  // Decided once per opening, when `instant` is left to the last input.
  const [keyed, setKeyed] = useState(false);
  const fast = instant ?? keyed;

  useEffect(() => {
    if (open) {
      setMounted(true);
      setClosing(false);
      return;
    }
    if (!mounted) return;
    setClosing(true);
    const id = window.setTimeout(() => setMounted(false), fast ? 0 : EXIT_MS);
    return () => window.clearTimeout(id);
  }, [open, mounted, fast]);

  useLayoutEffect(() => {
    const node = dialog.current;
    if (!mounted || !node || node.open) return;
    opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setKeyed(lastInputWasKey);
    node.showModal();
    // The given control, else one marked autofocus, else the ✕.
    (
      initialFocus?.current ??
      node.querySelector<HTMLElement>("[autofocus]") ??
      node.querySelector<HTMLElement>(".lt-sheet-head .lt-icon-btn")
    )?.focus();
    return () => {
      if (node.open) node.close();
      // Back to the control that opened it, if it is still on the page.
      if (opener.current?.isConnected) opener.current.focus();
    };
  }, [mounted, initialFocus]);

  if (!mounted) return null;
  return (
    <dialog
      ref={dialog}
      className="lt-sheet"
      data-width={width}
      data-instant={fast || undefined}
      data-closing={closing || undefined}
      aria-labelledby={titleId}
      aria-describedby={description ? descId : undefined}
      onCancel={(e) => {
        // Esc: closing is the owner's decision (it may keep state), and the exit plays.
        e.preventDefault();
        close.current();
      }}
      onKeyDown={(e) => {
        // Tab stays inside the sheet, wrapping at both ends (WebKit lets it leave a dialog).
        if (e.key !== "Tab") return;
        const items = [
          ...e.currentTarget.querySelectorAll<HTMLElement>(
            'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex="0"]',
          ),
        ].filter((el) => el.offsetParent !== null);
        if (items.length === 0) return;
        const first = items[0];
        const last = items[items.length - 1];
        if (e.shiftKey && document.activeElement === first) {
          e.preventDefault();
          last.focus();
        } else if (!e.shiftKey && document.activeElement === last) {
          e.preventDefault();
          first.focus();
        }
      }}
      onClick={(e) => {
        // A click on the dialog box itself (not its content) is a click on the backdrop.
        if (dismissable && e.target === e.currentTarget) close.current();
      }}
    >
      <div className="lt-sheet-body">
        <header className="lt-sheet-head">
          <div className="lt-sheet-titles">
            <h2 id={titleId} className="lt-sheet-title">
              {title}
            </h2>
            {description && (
              <div id={descId} className="lt-sheet-desc">
                {description}
              </div>
            )}
          </div>
          {closeButton && (
            <IconButton aria-label={closeLabel} title={closeLabel} onClick={() => close.current()}>
              <X className="h-3.5 w-3.5" />
            </IconButton>
          )}
        </header>
        <div className="lt-sheet-content">{children}</div>
        {footer && <footer className="lt-sheet-foot">{footer}</footer>}
      </div>
    </dialog>
  );
}
