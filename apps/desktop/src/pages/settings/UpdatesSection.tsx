import { Field, Group, Row, Section, Toggle } from "@/components/ui/primitives";
import type { SupportedLocale } from "@/lib/i18n";
import type { AppBootstrapState } from "@/lib/tauri";
import type { SectionContext } from "./shared";
import { UpdateRow } from "./UpdateRow";

/**
 * Settings > Updates. A build that cannot update itself shows only why; the proxy for
 * updates is under Network > Per-Service Proxy.
 */
export function UpdatesSection({
  t,
  locale,
  state,
  updatable,
  draft,
  problems,
  apply,
  edit,
  textProps,
  describe,
  urlMessage,
  fieldError,
}: SectionContext & { locale: SupportedLocale; state: AppBootstrapState; updatable: boolean }) {
  return (
    <>
      <Section>
        <Group>
          <UpdateRow t={t} locale={locale} version={state.app_version} update={state.update} />
          {updatable && (
            <Row label={t.updaterAutoLabel} description={t.updaterAuto}>
              <Toggle
                label={t.updaterAutoLabel}
                checked={draft.updater.auto_check_and_download}
                onChange={(v) =>
                  apply((c) => ({ ...c, updater: { ...c.updater, auto_check_and_download: v } }))
                }
              />
            </Row>
          )}
        </Group>
      </Section>
      {updatable && (
        <Section title={t.updaterNetworkTitle}>
          <Group>
            <Row
              label={<label htmlFor="set-updater-mirror">{t.updaterMirrorLabel}</label>}
              description={
                fieldError("updater.mirror_prefix") ??
                describe(urlMessage(problems.updaterMirror, t.urlNeedsHttps))
              }
            >
              <Field
                id="set-updater-mirror"
                width="lg"
                aria-invalid={problems.updaterMirror !== null || undefined}
                placeholder={t.optional}
                value={draft.updater.mirror_prefix ?? ""}
                onChange={(e) =>
                  edit((c) => ({
                    ...c,
                    updater: { ...c.updater, mirror_prefix: e.target.value || null },
                  }))
                }
                {...textProps}
              />
            </Row>
          </Group>
        </Section>
      )}
    </>
  );
}
