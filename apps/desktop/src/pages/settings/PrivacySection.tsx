import { Group, PushButton, Row, Section, Toggle } from "@/components/ui/primitives";
import type { Action } from "@/lib/hooks";
import type { SectionContext } from "./shared";

/** Settings > Privacy: what others learn about you, telemetry, diagnostics. */
export function PrivacySection({
  t,
  draft,
  apply,
  result,
  exportDiagnostics,
}: Pick<SectionContext, "t" | "draft" | "apply" | "result"> & { exportDiagnostics: Action<[]> }) {
  // There is no built-in statistics server: without one the switch would do nothing.
  const telemetryServer = (draft.telemetry.endpoint_url ?? "").trim() !== "";
  return (
    <>
      <Section>
        <Group>
          <Row label={t.showMyName} description={t.showMyNameDesc}>
            <Toggle
              label={t.showMyName}
              checked={draft.privacy.share_identity}
              onChange={(v) =>
                apply((c) => ({ ...c, privacy: { ...c.privacy, share_identity: v } }))
              }
            />
          </Row>
          <Row label={t.sharePresence} description={t.sharePresenceDesc}>
            <Toggle
              label={t.sharePresence}
              checked={draft.privacy.share_presence}
              onChange={(v) =>
                apply((c) => ({ ...c, privacy: { ...c.privacy, share_presence: v } }))
              }
            />
          </Row>
        </Group>
      </Section>
      <Section note={telemetryServer ? t.telemetryDesc : undefined}>
        <Group>
          {telemetryServer && (
            <Row label={t.settingsTelemetry}>
              <Toggle
                label={t.settingsTelemetry}
                checked={draft.telemetry.enabled}
                onChange={(v) =>
                  apply((c) => ({ ...c, telemetry: { ...c.telemetry, enabled: v } }))
                }
              />
            </Row>
          )}
          <Row label={t.exportDiagBtn} description={result("diagnostics") ?? t.exportDiagDesc}>
            <PushButton disabled={exportDiagnostics.pending} onClick={() => exportDiagnostics.run()}>
              {t.exportBtn}
            </PushButton>
          </Row>
        </Group>
      </Section>
    </>
  );
}
