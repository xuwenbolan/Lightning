import { Check, Copy, TriangleAlert } from "lucide-react";
import { IconButton } from "@/components/ui/primitives";
import { useCopy } from "@/lib/hooks";
import type { Dictionary } from "@/lib/i18n";
import type { CopyKind } from "@/lib/tauri";

/**
 * Copies a value that is shown next to it. The icon turns into a check, or into a warning when
 * the clipboard refused; the value itself is selectable, so it can still be copied by hand.
 */
export function CopyButton({
  t,
  value,
  label,
  kind,
}: {
  t: Dictionary;
  value: string;
  /** What is copied, when "Copy" alone would be ambiguous. */
  label?: string;
  /** `"own_share_link"` only for a link to one of this device's own shares (see `CopyKind`). */
  kind?: CopyKind;
}) {
  const { state, copy } = useCopy({ copied: t.copied, failed: t.copyFailed }, { kind });
  const name = label ?? t.copyValue;
  return (
    <IconButton
      aria-label={name}
      title={state === "copied" ? t.copied : state === "failed" ? t.copyFailed : name}
      // Nothing to copy until the value has loaded.
      disabled={value === ""}
      onClick={() => copy(value)}
    >
      {state === "copied" ? (
        <Check className="h-3.5 w-3.5" />
      ) : state === "failed" ? (
        <TriangleAlert className="lt-danger-text h-3.5 w-3.5" />
      ) : (
        <Copy className="h-3.5 w-3.5" />
      )}
    </IconButton>
  );
}
