import { useRef, useState } from "react";
import { ErrorText } from "@/components/ErrorText";
import { Sheet } from "@/components/ui/Sheet";
import { Field, Group, PushButton, Row, Toggle } from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { toProblem, type Problem } from "@/lib/errors";
import type { Dictionary } from "@/lib/i18n";
import { api, type AppConfig, type ConfigApplied } from "@/lib/tauri";
import { isImeEnter } from "@/lib/utils";
import { cleanDeviceName, DEVICE_NAME_MAX } from "@/lib/validate";

/**
 * "Add Your Name", from the startup notice: the name people see and whether they see it,
 * saved together in one `update_config` (the whole config).
 */
export function AddNameSheet({
  t,
  open,
  config,
  onClose,
  onSaved,
}: {
  t: Dictionary;
  open: boolean;
  config: AppConfig;
  onClose: () => void;
  onSaved: (cfg: AppConfig, applied: ConfigApplied) => void;
}) {
  const [name, setName] = useState(config.display_name ?? "");
  const [show, setShow] = useState(true);
  const [saving, setSaving] = useState(false);
  const [problem, setProblem] = useState<Problem | null>(null);
  const field = useRef<HTMLInputElement>(null);

  // A name is the point of this sheet: nothing to save until one is typed.
  const empty = cleanDeviceName(name) === null;

  async function save() {
    if (saving || empty) return;
    setSaving(true);
    setProblem(null);
    const next: AppConfig = {
      ...config,
      display_name: cleanDeviceName(name) ?? undefined,
      privacy: { ...config.privacy, share_identity: show },
    };
    try {
      const applied = await api.updateConfig(next);
      onSaved(next, applied);
      announce(t.addNameSaved);
    } catch (error) {
      setProblem(toProblem(error));
    } finally {
      setSaving(false);
    }
  }

  return (
    <Sheet
      open={open}
      onClose={onClose}
      title={t.addNameTitle}
      width="sm"
      initialFocus={field}
      closeLabel={t.close}
      closeButton={false}
      footer={
        <>
          <PushButton onClick={onClose}>{t.noticeNotNow}</PushButton>
          <PushButton variant="primary" disabled={saving || empty} onClick={() => void save()}>
            {t.addNameSave}
          </PushButton>
        </>
      }
    >
      <Group>
        <Row label={<label htmlFor="add-name-field">{t.yourName}</label>}>
          <Field
            ref={field}
            id="add-name-field"
            width="md"
            maxLength={DEVICE_NAME_MAX}
            // Not the device's name: that is not what people should call the user.
            placeholder={t.yourNamePlaceholder}
            value={name}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !isImeEnter(e)) void save();
            }}
          />
        </Row>
        <Row label={t.showNameToOthers}>
          <Toggle label={t.showNameToOthers} checked={show} onChange={setShow} />
        </Row>
      </Group>
      <p className="lt-note">{problem ? <ErrorText t={t} problem={problem} /> : t.nameNote}</p>
    </Sheet>
  );
}
