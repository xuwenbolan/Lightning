import { RefreshCw } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { PushButton, Row, StatusText } from "@/components/ui/primitives";
import type { Problem } from "@/lib/errors";
import { useAction } from "@/lib/hooks";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { relativeTime } from "@/lib/present";
import { formatBytes } from "@/lib/utils";
import { api, type UpdateErrorKind, type UpdateStatus } from "@/lib/tauri";

const FAILED: Record<UpdateErrorKind, (t: Dictionary) => string> = {
  settings: (t) => t.updaterFailedSettings,
  check: (t) => t.updaterFailedCheck,
  download: (t) => t.updaterFailedDownload,
  install: (t) => t.updaterFailedInstall,
};

/**
 * The version row of Settings > Updates, drawn from the updater's own state (which Rust keeps
 * fresh through `lightning://update-status`), so a check started in the background, a download
 * in progress and a deferred install all read the same as one started here.
 */
export function UpdateRow({
  t,
  locale,
  version,
  update,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  version: string;
  update: UpdateStatus;
}) {
  const check = useAction(async () => {
    await api.checkForUpdates();
  });
  const install = useAction(async (force: boolean) => {
    // "installing": the app restarts within seconds. "deferred" and "nothing_pending" show
    // through the status event.
    await api.applyPendingUpdate(force);
  });
  const cancel = useAction(async () => {
    await api.cancelPendingUpdate();
  });
  const busy = check.pending || install.pending || cancel.pending;

  // A failure of the command itself (the IPC, "still starting") is not in `last_error`.
  const commandProblem: Problem | null = check.problem ?? install.problem ?? cancel.problem;
  const lastError = update.last_error;

  let description: React.ReactNode = null;
  let actions: React.ReactNode = null;
  switch (update.phase) {
    case "unavailable":
      description =
        update.unavailable_reason === "dev_build"
          ? t.updaterUnavailableDev
          : update.unavailable_reason === "unsupported_platform"
            ? t.updaterUnavailablePlatform
            : t.updaterUnavailable;
      break;
    case "checking":
      description = <StatusText>{t.updaterChecking}</StatusText>;
      break;
    case "downloading": {
      const v = update.version ?? "";
      const total = update.total_bytes;
      description = (
        <StatusText>
          {total
            ? fmt(t.updaterDownloadingPct, {
                v,
                pct: Math.min(100, Math.floor((update.downloaded_bytes / total) * 100)),
              })
            : fmt(t.updaterDownloadedBytes, { v, size: formatBytes(update.downloaded_bytes) })}
        </StatusText>
      );
      break;
    }
    case "ready":
      if (update.install_deferred) {
        description = <StatusText>{t.updaterDeferred}</StatusText>;
        actions = (
          <>
            <PushButton disabled={busy} onClick={() => cancel.run()}>
              {t.updaterNotNow}
            </PushButton>
            <PushButton disabled={busy} onClick={() => install.run(true)}>
              {t.updaterRestartAnyway}
            </PushButton>
          </>
        );
      } else {
        description = <StatusText>{fmt(t.updaterReady, { v: update.version ?? "" })}</StatusText>;
        actions = (
          <PushButton variant="primary" disabled={busy} onClick={() => install.run(false)}>
            {t.updaterRestartBtn}
          </PushButton>
        );
      }
      break;
    case "installing":
      description = <StatusText>{t.updaterInstalling}</StatusText>;
      break;
    case "idle":
      // Idle after an answer from the endpoint means there was nothing newer.
      if (!lastError) {
        description = (
          <StatusText live={false}>
            {update.last_checked_at
              ? fmt(t.updaterUpToDateChecked, {
                  v: version,
                  time: relativeTime(locale, update.last_checked_at),
                })
              : t.updaterNotChecked}
          </StatusText>
        );
      }
      actions = (
        <PushButton disabled={busy} onClick={() => check.run()}>
          <RefreshCw className="h-3.5 w-3.5" aria-hidden />
          {lastError ? t.tryAgain : t.updaterCheckBtn}
        </PushButton>
      );
      break;
  }

  // The last attempt's failure stays visible until something succeeds; an install failure
  // leaves the update ready, so it shows next to the button that retries it. A check that
  // rejects reports the same failure in `last_error`, where it is named by its step, so that
  // wins over the command's bare rejection.
  const failure =
    lastError && (update.phase === "idle" || update.phase === "ready") ? (
      <ErrorText
        t={t}
        problem={{ code: "internal", detail: lastError.message }}
        text={FAILED[lastError.kind](t)}
      />
    ) : commandProblem !== null ? (
      <ErrorText t={t} problem={commandProblem} />
    ) : null;

  const notes = update.phase === "ready" && update.notes?.trim() ? update.notes.trim() : null;
  const row = (
    <Row
      label={fmt(t.currentVersion, { v: version })}
      description={
        failure || description ? (
          <>
            {description}
            {failure}
          </>
        ) : undefined
      }
    >
      {actions}
    </Row>
  );
  if (!notes) return row;
  return (
    <>
      {row}
      <details className="lt-disclosure">
        <summary className="lt-row">
          <div className="lt-row-main">{t.updaterWhatsNew}</div>
        </summary>
        <p className="lt-update-notes lt-selectable">{notes}</p>
      </details>
    </>
  );
}
