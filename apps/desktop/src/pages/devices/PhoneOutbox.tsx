import { X } from "lucide-react";
import { deviceDropTarget } from "@/components/DeviceTile";
import { ErrorText } from "@/components/ErrorText";
import { Group, IconButton, PushButton, Row, Section } from "@/components/ui/primitives";
import { pickPaths } from "@/lib/files";
import { useAction } from "@/lib/hooks";
import { fmt, type Dictionary } from "@/lib/i18n";
import { fileIcon } from "@/lib/present";
import { api, type OutboxItem, type TrustedDevice } from "@/lib/tauri";
import { formatBytes } from "@/lib/utils";

/**
 * Files queued for a phone. The phone fetches them from the bridge page when the user taps.
 * The queue itself comes from the window's data (kept current by `outbox_updated` events).
 */
export function PhoneOutbox({
  t,
  device,
  items,
  dropHover,
}: {
  t: Dictionary;
  device: TrustedDevice;
  items: OutboxItem[];
  /** Dragged files are over this section: a drop queues them for the phone. */
  dropHover: boolean;
}) {
  const send = useAction(async (folder: boolean) => {
    const picked = await pickPaths(folder);
    if (picked.length === 0) return;
    await api.queueForPhone(
      device.id,
      picked.map((item) => item.path),
    );
  });
  const remove = useAction(async (id: string) => {
    await api.removeOutboxItem(id);
  });
  const problem = send.problem ?? remove.problem;
  const mine = items.filter((i) => i.target_device_id === device.id);

  return (
    <Section title={t.outboxTitle} note={problem ? <ErrorText t={t} problem={problem} /> : t.outboxNote}>
      <div data-drop-target={deviceDropTarget(device.id)}>
        <Group active={dropHover}>
          {mine.length === 0 && (
            <Row label={<span className="lt-secondary">{t.outboxEmpty}</span>} />
          )}
          {mine.map((item) => {
            const Icon = fileIcon(item.name);
            const state =
              item.downloads === 0
                ? t.outboxWaiting
                : item.downloads === 1
                  ? t.outboxDownloaded
                  : fmt(t.outboxDownloadedTimes, { n: item.downloads });
            return (
              <Row
                key={item.id}
                title={item.name}
                leading={<Icon className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.5} />}
                label={item.name}
                description={`${formatBytes(item.size_bytes)} · ${state}`}
              >
                <IconButton
                  aria-label={fmt(t.removeItemNamed, { name: item.name })}
                  title={t.outboxRemove}
                  disabled={remove.pending}
                  onClick={() => remove.run(item.id)}
                >
                  <X className="h-3.5 w-3.5" />
                </IconButton>
              </Row>
            );
          })}
          <div className="lt-row lt-row-end">
            <PushButton disabled={send.pending} onClick={() => send.run(true)}>
              {t.outboxSendFolder}
            </PushButton>
            <PushButton variant="primary" disabled={send.pending} onClick={() => send.run(false)}>
              {t.outboxSendFiles}
            </PushButton>
          </div>
        </Group>
      </div>
    </Section>
  );
}
