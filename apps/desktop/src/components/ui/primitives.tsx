import React, { useEffect, useId, useRef, useState } from "react";
import { ChevronDown, ChevronsUpDown } from "lucide-react";
import { cn, comboFromEvent, displayCombo } from "@/lib/utils";

/* ---- Native-style building blocks (styled by the .lt-* classes in index.css) ---- */

/** A titled block of the page: optional heading, content, optional footnote. */
export function Section({
  title,
  note,
  children,
}: {
  title?: React.ReactNode;
  note?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <section className="lt-section">
      {title && <h3 className="lt-section-title">{title}</h3>}
      {children}
      {note && <p className="lt-note">{note}</p>}
    </section>
  );
}

/** A rounded list of rows separated by hairlines. */
export function Group({
  active,
  className,
  children,
}: {
  active?: boolean;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <div className={cn("lt-group", className)} data-active={active || undefined}>
      {children}
    </div>
  );
}

/** One row of a Group: label (+ description) on the left, a control on the right. */
export function Row({
  label,
  description,
  leading,
  children,
  indent,
  className,
  ...props
}: Omit<React.HTMLAttributes<HTMLDivElement>, "children"> & {
  label: React.ReactNode;
  description?: React.ReactNode;
  leading?: React.ReactNode;
  children?: React.ReactNode;
  indent?: boolean;
}) {
  return (
    <div className={cn("lt-row", className)} data-indent={indent || undefined} {...props}>
      {leading}
      <div className="lt-row-main">
        <div className="lt-truncate">{label}</div>
        {description && <div className="lt-row-desc">{description}</div>}
      </div>
      {children && <div className="lt-row-trailing">{children}</div>}
    </div>
  );
}

export function Toggle({
  checked,
  onChange,
  label,
  disabled,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      className="lt-switch"
      onClick={() => onChange(!checked)}
    />
  );
}

/**
 * Global shortcut field: click it, then press the new combination. Esc cancels, ⌫ turns the
 * shortcut off. `check` may refuse a combination (it returns the reason, which the caller
 * shows); the field then keeps listening.
 */
export function ShortcutRecorder({
  value,
  onChange,
  label,
  prompt,
  offLabel,
  check,
  onRecordingChange,
}: {
  /** The stored combo; "" when the shortcut is turned off. */
  value: string;
  onChange: (combo: string) => void;
  label: string;
  /** Shown while waiting for the key press. */
  prompt: string;
  /** Shown when no shortcut is set. */
  offLabel: string;
  check?: (combo: string) => boolean;
  /** The app's global shortcuts must be off while a combo is captured, or the OS eats it. */
  onRecordingChange?: (recording: boolean) => void;
}) {
  const [recording, setRecording] = useState(false);
  const valueId = useId();
  const notify = useRef(onRecordingChange);
  notify.current = onRecordingChange;
  useEffect(() => {
    if (!recording) return;
    notify.current?.(true);
    // Also runs when the field goes away mid-recording, so the shortcuts always come back.
    return () => notify.current?.(false);
  }, [recording]);

  return (
    <button
      type="button"
      className="lt-recorder"
      // The name stays the setting's name; the combo (or the prompt) is read as its value.
      aria-label={label}
      aria-describedby={valueId}
      data-recording={recording || undefined}
      data-empty={(!recording && value === "") || undefined}
      onClick={() => setRecording(true)}
      onBlur={() => setRecording(false)}
      onKeyDown={(e) => {
        if (!recording) return;
        if (e.key === "Tab") return;
        e.preventDefault();
        e.stopPropagation();
        const bare = !e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey;
        if (e.key === "Escape" && bare) {
          setRecording(false);
        } else if ((e.key === "Backspace" || e.key === "Delete") && bare) {
          onChange("");
          setRecording(false);
        } else {
          const combo = comboFromEvent(e);
          if (combo && (check?.(combo) ?? true)) {
            onChange(combo);
            setRecording(false);
          }
        }
      }}
    >
      <span id={valueId} aria-live="polite">
        {recording ? prompt : value === "" ? offLabel : displayCombo(value)}
      </span>
    </button>
  );
}

/** The id of the tab for `value` in a `Segmented kind="tabs"` that controls `panelId`. */
export const tabId = (panelId: string, value: string) => `${panelId}-tab-${value}`;

/**
 * Segmented control. As `kind="radio"` (the default) it picks one option of a setting; as
 * `kind="tabs"` it switches the view below it, whose element carries `id={controls}`,
 * `role="tabpanel"` and `aria-labelledby={tabId(controls, value)}`. Either way it is one stop in
 * the Tab order and the arrow keys move the selection, as in the native controls.
 */
export function Segmented<T extends string>({
  value,
  options,
  onChange,
  label,
  kind = "radio",
  controls,
}: {
  value: T;
  options: { value: T; label: React.ReactNode; disabled?: boolean; title?: string }[];
  onChange: (value: T) => void;
  /** What is being chosen, for assistive technology. */
  label: string;
  kind?: "radio" | "tabs";
  /** `kind="tabs"`: id of the panel the tabs switch. */
  controls?: string;
}) {
  const tabs = kind === "tabs";
  const group = useRef<HTMLDivElement>(null);

  function onKeyDown(e: React.KeyboardEvent) {
    const enabled = options.filter((o) => !o.disabled);
    const index = enabled.findIndex((o) => o.value === value);
    let next: number;
    if (e.key === "ArrowRight" || e.key === "ArrowDown") next = (index + 1) % enabled.length;
    else if (e.key === "ArrowLeft" || e.key === "ArrowUp")
      next = (index - 1 + enabled.length) % enabled.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = enabled.length - 1;
    else return;
    e.preventDefault();
    const target = enabled[next];
    if (!target || target.value === value) return;
    onChange(target.value);
    // Focus follows the selection: only the selected segment is in the Tab order.
    group.current?.querySelector<HTMLElement>(`[data-value="${target.value}"]`)?.focus();
  }

  return (
    <div
      ref={group}
      role={tabs ? "tablist" : "radiogroup"}
      aria-label={label}
      className="lt-seg"
      onKeyDown={onKeyDown}
    >
      {options.map((o) => {
        const selected = value === o.value;
        return (
          <button
            key={o.value}
            type="button"
            role={tabs ? "tab" : "radio"}
            id={tabs && controls ? tabId(controls, o.value) : undefined}
            aria-selected={tabs ? selected : undefined}
            aria-checked={tabs ? undefined : selected}
            aria-controls={tabs ? controls : undefined}
            data-value={o.value}
            data-selected={selected}
            tabIndex={selected ? 0 : -1}
            disabled={o.disabled}
            title={o.title}
            className="lt-seg-item"
            onClick={() => onChange(o.value)}
          >
            {o.label}
          </button>
        );
      })}
    </div>
  );
}

export function PushButton({
  variant = "default",
  size = "default",
  className,
  ...props
}: React.ComponentProps<"button"> & {
  variant?: "default" | "primary";
  size?: "default" | "lg";
}) {
  return (
    <button
      type="button"
      className={cn(
        "lt-btn",
        variant === "primary" && "lt-btn-primary",
        size === "lg" && "lt-btn-lg",
        className,
      )}
      {...props}
    />
  );
}

export function IconButton({ className, ...props }: React.ComponentProps<"button">) {
  return <button type="button" className={cn("lt-icon-btn", className)} {...props} />;
}

/**
 * Destructive action in two steps: a neutral trigger, then Cancel and Confirm in its place. Only
 * the confirming button is red, so a list of rows is not a column of warnings, and an
 * irreversible action is never one stray click away. Esc cancels.
 *
 * `onConfirm` reports its own failure (next to the row); this button only waits for it.
 */
export function ConfirmButton({
  label,
  confirmLabel,
  cancelLabel,
  onConfirm,
  danger,
  disabled,
}: {
  label: React.ReactNode;
  confirmLabel: React.ReactNode;
  cancelLabel: React.ReactNode;
  onConfirm: () => void | Promise<void>;
  /** The trailing button of a destructive row (the last group of a detail): red text. */
  danger?: boolean;
  disabled?: boolean;
}) {
  // "refocus" is "idle" that takes focus back, so keyboard focus survives the button swap.
  const [phase, setPhase] = useState<"idle" | "armed" | "busy" | "refocus">("idle");
  const group = useRef<HTMLSpanElement>(null);
  if (phase === "idle" || phase === "refocus") {
    return (
      <PushButton
        className={danger ? "lt-btn-danger" : undefined}
        autoFocus={phase === "refocus"}
        disabled={disabled}
        onClick={() => setPhase("armed")}
      >
        {label}
      </PushButton>
    );
  }
  const busy = phase === "busy";
  return (
    <span
      ref={group}
      className="lt-confirm"
      onKeyDown={(e) => {
        if (e.key !== "Escape" || busy) return;
        e.stopPropagation();
        setPhase("refocus");
      }}
    >
      {/* Focus lands on the safe choice. */}
      <PushButton autoFocus disabled={busy} onClick={() => setPhase("refocus")}>
        {cancelLabel}
      </PushButton>
      <PushButton
        className="lt-btn-danger"
        disabled={busy}
        onClick={async () => {
          setPhase("busy");
          try {
            await onConfirm();
          } finally {
            // Still mounted means the action failed or its row has not gone yet. The disabled
            // buttons dropped focus to the page; hand it to the trigger unless the user has
            // moved on to another control in the meantime.
            const active = document.activeElement;
            const adrift =
              !active || active === document.body || !!group.current?.contains(active);
            setPhase(adrift ? "refocus" : "idle");
          }
        }}
      >
        {confirmLabel}
      </PushButton>
    </span>
  );
}

export type FieldWidth = "xs" | "sm" | "md" | "lg" | "xl";

/**
 * Text field sized for a Row. `width` is the preferred width by what the field holds (a number,
 * a short name, text, a URL, a share link); a narrow row may still shrink it.
 */
export function Field({
  className,
  width,
  ...props
}: Omit<React.ComponentProps<"input">, "width"> & { width?: FieldWidth }) {
  return (
    <input className={cn("lt-field", className)} data-width={width} spellCheck={false} {...props} />
  );
}

/** Pop-up button. Keeps the native <select> so the menu itself is the platform's own. */
export function Select({ children, ...props }: React.SelectHTMLAttributes<HTMLSelectElement>) {
  return (
    <span className="lt-select">
      <select {...props}>{children}</select>
      <ChevronsUpDown className="lt-mac" />
      <ChevronDown className="lt-win" />
    </span>
  );
}

/* ---- Page scaffolding shared by every section ---- */

/**
 * Title bar of a page, left-aligned on every page. Doubles as the window drag region on macOS.
 * `align="center"` puts the controls on the axis of a centred content column (Send, Activity);
 * by default they sit at the trailing edge.
 */
export function Toolbar({
  title,
  scrolled,
  align,
  children,
}: {
  title: React.ReactNode;
  scrolled?: boolean;
  align?: "center";
  children?: React.ReactNode;
}) {
  return (
    <header
      className="lt-toolbar"
      data-scrolled={scrolled}
      data-align={align}
      data-tauri-drag-region
    >
      <div className="lt-toolbar-wide" data-tauri-drag-region>
        {/* Focusable from code only: a shortcut that switches the page lands here. */}
        <h2 className="lt-title" tabIndex={-1} data-tauri-drag-region>
          {title}
        </h2>
        {children}
      </div>
    </header>
  );
}

export function SectionHead({
  title,
  trailing,
}: {
  title: React.ReactNode;
  trailing?: React.ReactNode;
}) {
  return (
    <div className="lt-section-head">
      <h3>{title}</h3>
      {trailing && <span className="lt-secondary">{trailing}</span>}
    </div>
  );
}

export function StatusDot({ tone }: { tone: "ok" | "off" | "danger" }) {
  return <span aria-hidden className="lt-dot" data-tone={tone} />;
}

/**
 * Feedback next to the thing it is about: a result, a count, an error. It wraps and can be
 * selected, so an error is readable in full. By default it is a live region, announced to
 * assistive technology when it changes (politely, or at once when it is an error); pass
 * `live={false}` for text that describes the past, such as the error of an old transfer.
 */
export function StatusText({
  tone,
  live = true,
  className,
  children,
}: {
  tone?: "ok" | "danger";
  live?: boolean;
  className?: string;
  children?: React.ReactNode;
}) {
  return (
    <span
      className={cn("lt-status", className)}
      data-tone={tone}
      role={live ? (tone === "danger" ? "alert" : "status") : undefined}
    >
      {children}
    </span>
  );
}

export function IconTile({
  icon: Icon,
  size,
}: {
  icon: React.ComponentType<{ strokeWidth?: number }>;
  size?: "md" | "lg";
}) {
  return (
    <span className="lt-icon-tile" data-size={size}>
      <Icon strokeWidth={1.6} />
    </span>
  );
}

/**
 * A progress bar: determinate with `value` (0…1), else the indeterminate sweep. The fill is
 * scaled, not resized (`transform` only), and follows each new value linearly so its speed
 * stays honest. `paused` draws it in the quiet colour. `valueText` is what a screen reader
 * says instead of the bare percentage.
 */
export function Progress({
  value,
  label,
  paused,
  valueText,
  className,
}: {
  value?: number;
  label: string;
  paused?: boolean;
  valueText?: string;
  className?: string;
}) {
  const known = value !== undefined && Number.isFinite(value);
  return (
    <div
      className={cn("lt-progress", className)}
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={known ? Math.floor(value * 100) : undefined}
      aria-valuetext={valueText}
      data-indeterminate={!known || undefined}
      data-paused={paused || undefined}
    >
      <span
        style={known ? { transform: `scaleX(${Math.min(1, Math.max(0.02, value))})` } : undefined}
      />
    </div>
  );
}

export function EmptyState({
  icon: Icon,
  title,
  description,
  children,
}: {
  icon: React.ComponentType<{ strokeWidth?: number }>;
  title: React.ReactNode;
  description?: React.ReactNode;
  children?: React.ReactNode;
}) {
  return (
    <div className="lt-empty">
      <Icon strokeWidth={1.5} />
      <div className="lt-empty-title">{title}</div>
      {description && <div className="lt-secondary">{description}</div>}
      {children}
    </div>
  );
}

export const SearchField = React.forwardRef<
  HTMLInputElement,
  React.InputHTMLAttributes<HTMLInputElement> & { icon: React.ReactNode }
>(function SearchField({ icon, className, ...props }, ref) {
  return (
    <label className={cn("lt-search", className)}>
      {icon}
      <input ref={ref} type="search" spellCheck={false} autoComplete="off" {...props} />
    </label>
  );
});

/** A Raycast-style action: label plus its shortcut, clickable too. */
export function Action({
  label,
  keys,
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  label: React.ReactNode;
  keys?: string;
}) {
  return (
    <button type="button" className="lt-action" {...props}>
      {label}
      {keys && <span className="lt-kbd">{keys}</span>}
    </button>
  );
}
