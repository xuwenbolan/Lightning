import { Clock, KeyRound, Lock, Repeat, Unlock } from "lucide-react";
import { fmt, plural, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { hasPassword } from "@/lib/present";
import type { ShareRecord } from "@/lib/tauri";

/** The security state of a share, spelled out: transport, protection, lifetime, download budget. */
export function ShareFacts({
  share,
  t,
  locale,
}: {
  share: ShareRecord;
  t: Dictionary;
  locale: SupportedLocale;
}) {
  const viaOpenList = share.mode === "open_list_archive";
  const protectedByPassword = hasPassword(share);
  const expires = share.policy.expires_at
    ? new Date(share.policy.expires_at).toLocaleString(locale, {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      })
    : null;
  return (
    <div className="lt-facts">
      <span className="lt-fact">{viaOpenList ? t.methodOpenList : t.methodDirect}</span>
      {viaOpenList ? (
        share.encryption === "e2ee" ? (
          <span className="lt-fact" data-tone="ok">
            <Lock strokeWidth={2} aria-hidden />
            {t.factEncrypted}
          </span>
        ) : (
          <span className="lt-fact">
            <Unlock strokeWidth={2} aria-hidden />
            {t.factPlain}
          </span>
        )
      ) : (
        <span className="lt-fact" data-tone={protectedByPassword ? "ok" : undefined}>
          <KeyRound strokeWidth={2} aria-hidden />
          {protectedByPassword ? t.limitsSummaryPassword : t.limitsSummaryNoPassword}
        </span>
      )}
      <span className="lt-fact">
        <Clock strokeWidth={2} aria-hidden />
        {expires ? fmt(t.factExpiresAt, { t: expires }) : t.limitsSummaryNever}
      </span>
      {!viaOpenList && (
        <span className="lt-fact">
          <Repeat strokeWidth={2} aria-hidden />
          {share.policy.burn_after_read
            ? t.factOneTime
            : share.policy.max_downloads
              ? plural(locale, t.limitsSummaryDownloads, share.policy.max_downloads)
              : t.limitsSummaryUnlimited}
        </span>
      )}
    </div>
  );
}
