import { Fingerprint } from "@/components/ui/Fingerprint";
import { Group, Row, Section, Toggle } from "@/components/ui/primitives";
import type { Dictionary } from "@/lib/i18n";
import type { AppBootstrapState } from "@/lib/tauri";
import type { SectionContext } from "./shared";

/** Settings > Advanced: the phone connection service and this device's identity. */
export function AdvancedSection({
  t,
  state,
  draft,
  apply,
  fieldError,
}: Pick<SectionContext, "t" | "draft" | "apply" | "fieldError"> & { state: AppBootstrapState }) {
  return (
    <>
      <Section title={t.advancedNetwork} note={fieldError("bridge.port") ?? t.restartToApply}>
        <Group>
          <Row label={t.bridgeEnabled} description={t.bridgeEnabledDesc}>
            <Toggle
              label={t.bridgeEnabled}
              checked={draft.bridge.enabled}
              onChange={(v) => apply((c) => ({ ...c, bridge: { ...c.bridge, enabled: v } }))}
            />
          </Row>
          <Row label={t.bridgeMdns} description={t.bridgeMdnsDesc}>
            <Toggle
              label={t.bridgeMdns}
              checked={draft.bridge.enable_mdns}
              onChange={(v) => apply((c) => ({ ...c, bridge: { ...c.bridge, enable_mdns: v } }))}
            />
          </Row>
        </Group>
      </Section>
      <Section title={t.advancedIdentity}>
        <Group>
          <NodeIdRow t={t} nodeId={state.node_id} />
        </Group>
      </Section>
    </>
  );
}

/** The same Device ID as on Devices & People (grouped, monospaced); the full id in the
 *  tooltip and on the clipboard. */
function NodeIdRow({ t, nodeId }: { t: Dictionary; nodeId: string }) {
  return (
    <Row label={t.deviceIdLabel}>
      <Fingerprint nodeId={nodeId} copy />
    </Row>
  );
}
