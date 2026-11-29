import { useState } from "react";
import { X } from "lucide-react";
import { IconButton, Row, ShortcutRecorder, StatusText } from "@/components/ui/primitives";
import { fmt, type Dictionary } from "@/lib/i18n";
import { api, type ShortcutError } from "@/lib/tauri";
import { isMac } from "@/lib/utils";
import { comboProblem, type ComboProblem } from "@/lib/validate";

/**
 * One global shortcut as a settings row: the recorder, a way to turn the shortcut off, and,
 * under the label, whatever is wrong with it (a combination that was refused while recording,
 * or one the system would not register).
 */
export function ShortcutField({
  t,
  label,
  value,
  other,
  error,
  message,
  onChange,
}: {
  t: Dictionary;
  label: string;
  value: string;
  /** The app's other global shortcut; the two must differ. */
  other: string;
  /** Why the system could not register the saved shortcut, if it could not. */
  error?: ShortcutError | null;
  /** Something the page has to say about the last change (it was undone, say). */
  message?: string | null;
  onChange: (combo: string) => void;
}) {
  const [refused, setRefused] = useState<ComboProblem | null>(null);

  let problem: string | null = null;
  if (refused === "modifier") problem = isMac() ? t.hotkeyNeedsModifierMac : t.hotkeyNeedsModifier;
  else if (refused === "duplicate") problem = t.hotkeyDuplicate;
  else if (message) problem = message;
  else if (error?.kind === "duplicate") problem = t.hotkeyDuplicate;
  else if (error?.kind === "invalid") problem = t.hotkeyInvalid;
  else if (error) problem = t.hotkeyUnavailable;

  return (
    <Row
      label={label}
      description={
        problem && (
          // The raw reason from the system is English and technical; it stays in the tooltip.
          <StatusText tone="danger">
            <span title={!refused && !message ? error?.detail : undefined}>{problem}</span>
          </StatusText>
        )
      }
    >
      <ShortcutRecorder
        label={label}
        prompt={t.hotkeyPress}
        offLabel={t.hotkeyOff}
        value={value}
        check={(combo) => {
          const found = comboProblem(combo, other);
          setRefused(found);
          return found === null;
        }}
        onRecordingChange={(recording) => {
          if (!recording) setRefused(null);
          // A combo that is registered right now never reaches the page: the system runs its
          // action instead. Rust resumes by itself if this window goes away mid-recording.
          void api.setShortcutsSuspended(recording).catch(() => {});
        }}
        onChange={onChange}
      />
      {value !== "" && (
        <IconButton
          aria-label={fmt(t.hotkeyClear, { name: label })}
          title={t.hotkeyClearShort}
          onClick={() => onChange("")}
        >
          <X className="h-3.5 w-3.5" />
        </IconButton>
      )}
    </Row>
  );
}
