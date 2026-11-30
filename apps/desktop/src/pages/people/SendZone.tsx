import { ArrowUpFromLine } from "lucide-react";
import { PushButton } from "@/components/ui/primitives";
import { fmt, type Dictionary } from "@/lib/i18n";
import { shortcut } from "@/lib/utils";

/**
 * The compact drop zone of a detail pane: files dropped here (or picked with Send Files…) go
 * to this person or device. Carries `data-primary`, which ↩ in the list focuses.
 */
export function SendZone({
  t,
  name,
  target,
  title,
  dropHover,
  busy,
  onPick,
}: {
  t: Dictionary;
  name: string;
  /** `data-drop-target` (`person:<id>`, `device:<id>`). */
  target: string;
  /** What the zone says; "Drop files here to send to {name}" by default. */
  title?: string;
  dropHover: boolean;
  busy?: boolean;
  onPick: (folder: boolean) => void;
}) {
  return (
    <div
      className="lt-drop lt-drop-compact"
      data-drop-target={target}
      data-active={dropHover || undefined}
      role="group"
      aria-label={fmt(t.peopleSendFilesTo, { name })}
    >
      <ArrowUpFromLine className="lt-drop-icon" strokeWidth={1.6} aria-hidden />
      <span className="lt-drop-text lt-secondary">{title ?? fmt(t.peopleDropHere, { name })}</span>
      <PushButton
        data-primary
        disabled={busy}
        aria-keyshortcuts={shortcut("O").includes("⌘") ? "Meta+O" : "Control+O"}
        title={shortcut("O")}
        onClick={() => onPick(false)}
      >
        {t.outboxSendFiles}
      </PushButton>
    </div>
  );
}
