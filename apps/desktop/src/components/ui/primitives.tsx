import React, { useState } from "react";
import { ChevronDown, ChevronsUpDown } from "lucide-react";
import { cn, comboFromEvent, displayCombo } from "@/lib/utils";

export function Button({
  className,
  variant = "default",
  size = "default",
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: "default" | "secondary" | "outline" | "ghost" | "destructive";
  size?: "default" | "sm" | "icon";
}) {
  const variants = {
    default: "bg-primary text-primary-foreground hover:opacity-90 shadow-sm",
    secondary: "bg-secondary text-secondary-foreground hover:bg-secondary/80",
    outline: "border border-input bg-transparent hover:bg-accent/60",
    ghost: "hover:bg-accent/60",
    destructive: "bg-destructive text-destructive-foreground hover:opacity-90",
  };
  const sizes = {
    default: "h-9 px-4 py-2 text-sm",
    sm: "h-8 px-3 text-xs",
    icon: "h-8 w-8",
  };
  return (
    <button
      className={cn(
        "inline-flex items-center justify-center gap-2 rounded-lg font-medium transition-all disabled:pointer-events-none disabled:opacity-50",
        variants[variant],
        sizes[size],
        className,
      )}
      {...props}
    />
  );
}

export function Card({ className, ...props }: React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      className={cn("native-card rounded-xl border border-border/70 p-4 shadow-sm", className)}
      {...props}
    />
  );
}

export function Input({ className, ...props }: React.InputHTMLAttributes<HTMLInputElement>) {
  return (
    <input
      className={cn(
        "flex h-9 w-full rounded-lg border border-input bg-background/70 px-3 py-1 text-sm shadow-sm transition-colors placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
        className,
      )}
      {...props}
    />
  );
}

export function Badge({
  className,
  variant = "secondary",
  ...props
}: React.HTMLAttributes<HTMLSpanElement> & {
  variant?: "default" | "secondary" | "success" | "warning" | "destructive";
}) {
  const styles = {
    default: "bg-primary/15 text-primary border-primary/30",
    secondary: "bg-secondary text-secondary-foreground border-border",
    success: "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 border-emerald-500/30",
    warning: "bg-amber-500/15 text-amber-600 dark:text-amber-400 border-amber-500/30",
    destructive: "bg-destructive/15 text-destructive border-destructive/30",
  };
  return (
    <span
      className={cn(
        "inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium",
        styles[variant],
        className,
      )}
      {...props}
    />
  );
}

export function Switch({
  checked,
  onCheckedChange,
  disabled,
}: {
  checked: boolean;
  onCheckedChange: (checked: boolean) => void;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => onCheckedChange(!checked)}
      className={cn(
        "relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full border-2 border-transparent transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50",
        checked ? "bg-primary" : "bg-muted-foreground/30",
      )}
    >
      <span
        className={cn(
          "pointer-events-none block h-4 w-4 rounded-full bg-white shadow transition-transform",
          checked ? "translate-x-4" : "translate-x-0",
        )}
      />
    </button>
  );
}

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

export function RadioDot({ checked }: { checked: boolean }) {
  return <span aria-hidden className="lt-radio" data-checked={checked} />;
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

/** Global shortcut field: click it, then press the new combination. Esc cancels. */
export function ShortcutRecorder({
  value,
  onChange,
  label,
  prompt,
}: {
  value: string;
  onChange: (combo: string) => void;
  label: string;
  /** Shown while waiting for the key press. */
  prompt: string;
}) {
  const [recording, setRecording] = useState(false);
  return (
    <button
      type="button"
      className="lt-recorder"
      aria-label={label}
      data-recording={recording || undefined}
      onClick={() => setRecording(true)}
      onBlur={() => setRecording(false)}
      onKeyDown={(e) => {
        if (!recording) return;
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          setRecording(false);
          return;
        }
        if (e.key === "Tab") return;
        e.preventDefault();
        e.stopPropagation();
        const combo = comboFromEvent(e);
        if (combo) {
          onChange(combo);
          setRecording(false);
        }
      }}
    >
      {recording ? prompt : displayCombo(value)}
    </button>
  );
}

export function Segmented<T extends string>({
  value,
  options,
  onChange,
}: {
  value: T;
  options: { value: T; label: React.ReactNode }[];
  onChange: (value: T) => void;
}) {
  return (
    <div role="tablist" className="lt-seg">
      {options.map((o) => (
        <button
          key={o.value}
          role="tab"
          aria-selected={value === o.value}
          className="lt-seg-item"
          onClick={() => onChange(o.value)}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function PushButton({
  variant = "default",
  size = "default",
  className,
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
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

export function IconButton({ className, ...props }: React.ButtonHTMLAttributes<HTMLButtonElement>) {
  return <button type="button" className={cn("lt-icon-btn", className)} {...props} />;
}

/** Text field sized for a Row. */
export function Field({ className, ...props }: React.InputHTMLAttributes<HTMLInputElement>) {
  return <input className={cn("lt-field", className)} spellCheck={false} {...props} />;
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

/** Title bar of a page, left-aligned on every page. Doubles as the window drag region on macOS. */
export function Toolbar({
  title,
  scrolled,
  children,
}: {
  title: React.ReactNode;
  scrolled?: boolean;
  children?: React.ReactNode;
}) {
  return (
    <header className="lt-toolbar" data-scrolled={scrolled} data-tauri-drag-region>
      <div className="lt-toolbar-wide" data-tauri-drag-region>
        <h2 className="lt-title" data-tauri-drag-region>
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

export function StatusDot({ tone }: { tone: "ok" | "off" | "warn" | "danger" }) {
  return <span aria-hidden className="lt-dot" data-tone={tone} />;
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

/** Linear progress. `value` in 0…1; omit it while the size is still unknown. */
export function Progress({ value, label }: { value?: number; label: string }) {
  const known = value !== undefined && Number.isFinite(value);
  return (
    <div
      className="lt-progress"
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={known ? Math.round(value * 100) : undefined}
      data-indeterminate={!known || undefined}
    >
      <span style={known ? { width: `${Math.max(2, value * 100)}%` } : undefined} />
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
  tone,
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  label: React.ReactNode;
  keys?: string;
  tone?: "danger";
}) {
  return (
    <button type="button" className="lt-action" data-tone={tone} {...props}>
      {label}
      {keys && <span className="lt-kbd">{keys}</span>}
    </button>
  );
}
