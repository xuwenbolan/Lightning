import { useState } from "react";
import { NoticeBar } from "@/components/NoticeBar";
import type { Dictionary } from "@/lib/i18n";
import {
  answerNameNotice,
  isDangerNotice,
  nameNoticeAnswered,
  orderNotices,
  wantsNameNotice,
} from "@/lib/notices";
import type { AppConfig, BridgeStatus, ConfigApplied, StartupNotice } from "@/lib/tauri";
import type { SettingsCategory } from "@/pages/SettingsPage";
import { AddNameSheet } from "@/pages/settings/AddNameSheet";

/** A sentence and the space before the next one: none after Chinese full stops. */
const afterSentence = (text: string) => (/[。！？]$/.test(text) ? text : `${text} `);

const storage = () => (typeof window !== "undefined" ? window.localStorage : undefined);

/**
 * The notices above every page: what the core worked around at startup (danger first, then in
 * the order they came), and once per install the invitation to add a name people will see.
 */
export function StartupNotices({
  t,
  notices,
  onDismiss,
  onOpenSettings,
  config,
  onConfigSaved,
  bridge,
}: {
  t: Dictionary;
  notices: StartupNotice[];
  onDismiss: (notice: StartupNotice) => void;
  onOpenSettings: (category: SettingsCategory) => void;
  config: AppConfig;
  onConfigSaved: (cfg: AppConfig, applied: ConfigApplied) => void;
  /** The LAN bridge: says when its certificate was made anew this start. */
  bridge: BridgeStatus | null;
}) {
  const [tlsSeen, setTlsSeen] = useState(false);
  const tlsReplaced =
    !tlsSeen && bridge?.state === "running" && bridge.tls_enabled && bridge.tls_certificate_replaced;
  const [answered, setAnswered] = useState(() => nameNoticeAnswered(storage()));
  const [sheet, setSheet] = useState(false);
  const answer = () => {
    answerNameNotice(storage());
    setAnswered(true);
  };

  return (
    <>
      {orderNotices(notices).map((notice) => {
        const dismiss = () => onDismiss(notice);
        switch (notice.kind) {
          case "blob_store_reset":
          case "identity_reset":
          case "state_db_recovered":
            return (
              <NoticeBar
                key={notice.kind}
                tone={isDangerNotice(notice) ? "danger" : undefined}
                dismissLabel={t.close}
                onDismiss={dismiss}
              >
                {afterSentence(
                  notice.kind === "blob_store_reset"
                    ? t.noticeBlobStoreReset
                    : notice.kind === "identity_reset"
                      ? t.noticeIdentityReset
                      : t.noticeStateDbRecovered,
                )}
                {t.noticeConfigBackup}{" "}
                <span className="lt-mono lt-selectable">{notice.backup_path}</span>
              </NoticeBar>
            );
          case "relay_url_ignored":
            return (
              <NoticeBar
                key={notice.kind}
                action={t.noticeOpenSettings}
                onAction={() => {
                  dismiss();
                  onOpenSettings("network");
                }}
                dismissLabel={t.close}
                onDismiss={dismiss}
              >
                {t.noticeRelayIgnored}
              </NoticeBar>
            );
          case "config_recovered":
            return (
              <NoticeBar key={notice.kind} dismissLabel={t.close} onDismiss={dismiss}>
                {notice.backup_path
                  ? afterSentence(notice.full_reset ? t.noticeConfigReset : t.noticeConfigRepaired)
                  : notice.full_reset
                    ? t.noticeConfigReset
                    : t.noticeConfigRepaired}
                {notice.backup_path && (
                  <>
                    {t.noticeConfigBackup}{" "}
                    <span className="lt-mono lt-selectable">{notice.backup_path}</span>
                  </>
                )}
              </NoticeBar>
            );
          // Also added while running, by the `ios_profile_outdated` event (a rename).
          case "ios_profile_outdated":
            return (
              <NoticeBar key={notice.kind} dismissLabel={t.close} onDismiss={dismiss}>
                {t.noticeIosProfileOutdated}
              </NoticeBar>
            );
          default:
            return null;
        }
      })}
      {tlsReplaced && (
        <NoticeBar dismissLabel={t.close} onDismiss={() => setTlsSeen(true)}>
          {t.noticeTlsReplaced}
        </NoticeBar>
      )}
      {wantsNameNotice(config, answered) && (
        <NoticeBar
          action={t.addName}
          onAction={() => setSheet(true)}
          dismissLabel={t.noticeNotNow}
          onDismiss={answer}
        >
          {t.noticeNamePrompt}
        </NoticeBar>
      )}
      {sheet && (
        <AddNameSheet
          t={t}
          open={sheet}
          config={config}
          onClose={() => setSheet(false)}
          onSaved={(cfg, applied) => {
            onConfigSaved(cfg, applied);
            setSheet(false);
            answer();
          }}
        />
      )}
    </>
  );
}
