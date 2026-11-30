import { Group, Row, Section, Select, Toggle } from "@/components/ui/primitives";
import { fmt } from "@/lib/i18n";
import type { SectionContext } from "./shared";

/** Settings > Clipboard: history and sync, and what is never kept or synced. */
export function ClipboardSection({
  t,
  draft,
  apply,
}: Pick<SectionContext, "t" | "draft" | "apply">) {
  return (
    <Section note={fmt(t.clipboardNote, { history: t.clipboardRecord })}>
      <Group>
        <Row label={t.clipboardRecord} description={t.clipboardRecordDesc}>
          <Toggle
            label={t.clipboardRecord}
            checked={draft.clipboard.enabled}
            onChange={(v) => apply((c) => ({ ...c, clipboard: { ...c.clipboard, enabled: v } }))}
          />
        </Row>
        <Row
          label={t.clipboardSync}
          description={
            <>
              {t.clipboardSyncDesc} {t.clipboardLanOnly}
            </>
          }
        >
          <Toggle
            label={t.clipboardSync}
            checked={draft.clipboard.enabled && draft.clipboard.sync_with_trusted_devices}
            disabled={!draft.clipboard.enabled}
            onChange={(v) =>
              apply((c) => ({ ...c, clipboard: { ...c.clipboard, sync_with_trusted_devices: v } }))
            }
          />
        </Row>
        <Row
          label={<label htmlFor="set-clip-history">{t.clipboardHistoryLimit}</label>}
          description={t.clipboardHistoryLimitDesc}
        >
          <Select
            id="set-clip-history"
            value={String(draft.clipboard.max_history)}
            onChange={(e) =>
              apply((c) => ({
                ...c,
                clipboard: { ...c.clipboard, max_history: Number(e.target.value) },
              }))
            }
          >
            {[50, 100, 200, 500].map((n) => (
              <option key={n} value={n}>
                {fmt(t.itemsCount, { n })}
              </option>
            ))}
          </Select>
        </Row>
      </Group>
    </Section>
  );
}
