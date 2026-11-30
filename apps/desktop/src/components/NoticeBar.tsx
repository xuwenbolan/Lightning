import { AlertTriangle, X } from "lucide-react";
import { IconButton, PushButton } from "@/components/ui/primitives";

/**
 * Something the user should know that belongs to no single control: data that could not be
 * loaded, a setting that was repaired at startup. Sits above the page, says it once, and offers
 * the one action that helps.
 */
export function NoticeBar({
  tone,
  children,
  action,
  onAction,
  dismissLabel,
  onDismiss,
}: {
  tone?: "danger";
  children: React.ReactNode;
  action?: string;
  onAction?: () => void;
  dismissLabel?: string;
  onDismiss?: () => void;
}) {
  return (
    <div className="lt-notice" data-tone={tone} role={tone === "danger" ? "alert" : "status"}>
      {tone === "danger" && <AlertTriangle className="lt-notice-icon" strokeWidth={2} aria-hidden />}
      <div className="lt-notice-text">{children}</div>
      {action && onAction && <PushButton onClick={onAction}>{action}</PushButton>}
      {dismissLabel && onDismiss && (
        <IconButton aria-label={dismissLabel} title={dismissLabel} onClick={onDismiss}>
          <X className="h-3.5 w-3.5" />
        </IconButton>
      )}
    </div>
  );
}
