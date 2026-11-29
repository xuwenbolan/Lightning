import { useId } from "react";
import { ChevronRight, ShieldCheck, Unlock } from "lucide-react";
import {
  Field,
  Group,
  Row,
  Section,
  SectionHead,
  Segmented,
  Select,
  StatusText,
  Toggle,
} from "@/components/ui/primitives";
import { fmt, plural, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import type { LinkOptions } from "@/lib/share-request";
import { parseDownloadLimit } from "@/lib/validate";

/**
 * How a share link is delivered and what it allows. The method is always visible; the limits
 * are folded behind "Options" with a one-line summary, and only what the chosen method can
 * enforce is offered.
 */
export function LinkSection({
  t,
  locale,
  options,
  setOptions,
  open,
  setOpen,
  openlistConfigured,
  onOpenListSetup,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  options: LinkOptions;
  setOptions: (patch: Partial<LinkOptions>) => void;
  open: boolean;
  setOpen: (open: boolean) => void;
  openlistConfigured: boolean;
  onOpenListSetup: () => void;
}) {
  const viaOpenList = options.mode === "open_list_archive";
  const limit = parseDownloadLimit(options.maxDownloads);
  const limitInvalid = !viaOpenList && !options.burnAfterRead && !limit.ok;
  const limitHelp = useId();
  const panel = useId();

  const expiryLabel: Record<string, string> = {
    "1": t.expiry1h,
    "24": t.expiry24h,
    "168": t.expiry7d,
    "720": t.expiry30d,
  };
  // One-line answer to "who can open this, and for how long?" shown while the options are folded.
  const limitsSummary = [
    !viaOpenList &&
      (options.password.trim() ? t.limitsSummaryPassword : t.limitsSummaryNoPassword),
    options.ttlHours
      ? fmt(t.limitsSummaryExpiry, { t: expiryLabel[options.ttlHours] ?? options.ttlHours })
      : t.limitsSummaryNever,
    !viaOpenList &&
      (options.burnAfterRead
        ? t.limitBurn
        : !limit.ok
          ? t.limitDownloadsInvalidShort
          : limit.value
            ? plural(locale, t.limitsSummaryDownloads, limit.value)
            : t.limitsSummaryUnlimited),
  ]
    .filter(Boolean)
    .join(" · ");

  return (
    <Section>
      <SectionHead title={t.linkTitle} trailing={t.linkSubtitle} />
      <Segmented
        label={t.linkMethod}
        value={options.mode}
        onChange={(mode) => setOptions({ mode })}
        options={[
          { value: "p2p_seeding", label: t.methodDirect },
          { value: "open_list_archive", label: t.methodOpenList },
        ]}
      />
      {viaOpenList && !openlistConfigured ? (
        // The method stays selectable so it can be discovered; what is missing is said here,
        // with the way to fix it, instead of failing after "Create Link".
        <p className="lt-note">
          {t.openlistSetupNeeded}{" "}
          <button type="button" className="lt-link lt-link-inline" onClick={onOpenListSetup}>
            {t.openlistSetupAction}
          </button>
        </p>
      ) : (
        <p className="lt-note">{viaOpenList ? t.methodOpenListDesc : t.methodDirectDesc}</p>
      )}

      <div className="lt-inline-bar">
        <span className="lt-facts">
          {viaOpenList && options.encryption === "plain_direct" ? (
            <span className="lt-fact">
              <Unlock strokeWidth={2} aria-hidden />
              {t.factPlain}
            </span>
          ) : (
            <span className="lt-fact" data-tone="ok">
              <ShieldCheck strokeWidth={2} aria-hidden />
              {t.factEncrypted}
            </span>
          )}
          {!open && <span className="lt-fact">{limitsSummary}</span>}
        </span>
        <button
          type="button"
          className="lt-link"
          aria-expanded={open}
          aria-controls={panel}
          onClick={() => setOpen(!open)}
        >
          {t.shareOptions}
          <ChevronRight className="lt-chevron" strokeWidth={2.25} aria-hidden />
        </button>
      </div>

      {open && (
        <div id={panel} className="lt-appear">
          <Group>
            {viaOpenList && (
              <Row label={t.encryptUpload} description={t.encryptUploadDesc}>
                <Toggle
                  label={t.encryptUpload}
                  checked={options.encryption === "e2ee"}
                  onChange={(on) => setOptions({ encryption: on ? "e2ee" : "plain_direct" })}
                />
              </Row>
            )}
            {!viaOpenList && (
              <Row label={t.limitPassword}>
                <Field
                  type="password"
                  width="md"
                  aria-label={t.limitPassword}
                  autoComplete="new-password"
                  placeholder={t.limitPasswordPlaceholder}
                  value={options.password}
                  onChange={(e) => setOptions({ password: e.target.value })}
                />
              </Row>
            )}
            <Row label={t.limitExpiry}>
              <Select
                aria-label={t.limitExpiry}
                value={options.ttlHours}
                onChange={(e) => setOptions({ ttlHours: e.target.value })}
              >
                <option value="1">{t.expiry1h}</option>
                <option value="24">{t.expiry24h}</option>
                <option value="168">{t.expiry7d}</option>
                <option value="720">{t.expiry30d}</option>
                <option value="">{t.expiryNever}</option>
              </Select>
            </Row>
            {!viaOpenList && (
              <>
                <Row
                  label={t.limitDownloads}
                  description={
                    limitInvalid && (
                      <StatusText tone="danger">
                        <span id={limitHelp}>{t.limitDownloadsInvalid}</span>
                      </StatusText>
                    )
                  }
                >
                  <Field
                    // Free text checked by `parseDownloadLimit`: a number input still lets
                    // decimals and signs through and reports them as an empty value.
                    inputMode="numeric"
                    width="xs"
                    aria-label={t.limitDownloads}
                    aria-invalid={limitInvalid || undefined}
                    aria-describedby={limitInvalid ? limitHelp : undefined}
                    placeholder={t.limitDownloadsPlaceholder}
                    value={options.burnAfterRead ? "1" : options.maxDownloads}
                    disabled={options.burnAfterRead}
                    onChange={(e) => setOptions({ maxDownloads: e.target.value })}
                  />
                </Row>
                <Row label={t.limitBurn} description={t.limitBurnDesc}>
                  <Toggle
                    label={t.limitBurn}
                    checked={options.burnAfterRead}
                    onChange={(on) => setOptions({ burnAfterRead: on })}
                  />
                </Row>
              </>
            )}
          </Group>
          {viaOpenList && <p className="lt-note">{t.limitsOpenListNote}</p>}
        </div>
      )}
    </Section>
  );
}
