import { ShortcutField } from "@/components/ShortcutField";
import { Field, Group, PushButton, Row, Section, Select, Toggle } from "@/components/ui/primitives";
import type { Action } from "@/lib/hooks";
import type { AppBootstrapState, HotkeyConfig, LocaleSetting, ThemeSetting } from "@/lib/tauri";
import { isMac } from "@/lib/utils";
import { DEVICE_NAME_MAX } from "@/lib/validate";
import type { SectionContext, ShortcutName } from "./shared";

export function GeneralSection({
  t,
  draft,
  problems,
  apply,
  edit,
  textProps,
  describe,
  result,
  fieldError,
  state,
  platform,
  shortcutNote,
  setShortcutNote,
  saveShortcut,
  defaults,
  shortcutsAreDefault,
  winMenu,
}: SectionContext & {
  state: AppBootstrapState;
  platform: string;
  shortcutNote: { name: ShortcutName; text: string } | null;
  setShortcutNote: (note: { name: ShortcutName; text: string } | null) => void;
  saveShortcut: (name: ShortcutName, combo: string) => Promise<void>;
  defaults: HotkeyConfig;
  shortcutsAreDefault: boolean;
  winMenu: Action<[enable: boolean]>;
}) {
  const nameShown = draft.privacy.share_identity;
  return (
    <>
      <Section title={t.sectionYou}>
        <Group>
          <Row
            label={<label htmlFor="set-display-name">{t.yourName}</label>}
            description={
              fieldError("display_name") ??
              (nameShown ? (
                t.yourNameDesc
              ) : (
                <>
                  {t.yourNameHidden}{" "}
                  <button
                    type="button"
                    className="lt-link lt-link-inline"
                    onClick={() =>
                      apply((c) => ({ ...c, privacy: { ...c.privacy, share_identity: true } }))
                    }
                  >
                    {t.yourNameTurnOn}
                  </button>
                </>
              ))
            }
          >
            <Field
              id="set-display-name"
              width="md"
              maxLength={DEVICE_NAME_MAX}
              placeholder={draft.device_name}
              value={draft.display_name ?? ""}
              onChange={(e) => edit((c) => ({ ...c, display_name: e.target.value }))}
              {...textProps}
            />
          </Row>
          <Row
            label={<label htmlFor="set-device-name">{t.deviceName}</label>}
            description={
              fieldError("device_name") ??
              describe(problems.deviceName && t.settingsNameRequired, t.deviceNameDesc)
            }
          >
            <Field
              id="set-device-name"
              width="md"
              aria-invalid={problems.deviceName !== null || undefined}
              maxLength={DEVICE_NAME_MAX}
              value={draft.device_name}
              onChange={(e) => edit((c) => ({ ...c, device_name: e.target.value }))}
              {...textProps}
            />
          </Row>
        </Group>
      </Section>
      <Section>
        <Group>
          <Row label={t.settingsLanguage}>
            <Select
              aria-label={t.settingsLanguage}
              value={draft.locale}
              onChange={(e) =>
                apply((c) => ({ ...c, locale: e.target.value as LocaleSetting }))
              }
            >
              <option value="auto">{t.optionAuto}</option>
              <option value="zh-CN">简体中文</option>
              <option value="en-US">English</option>
            </Select>
          </Row>
          <Row label={t.settingsTheme}>
            <Select
              aria-label={t.settingsTheme}
              value={draft.theme}
              onChange={(e) =>
                apply((c) => ({ ...c, theme: e.target.value as ThemeSetting }))
              }
            >
              <option value="system">{t.optionAuto}</option>
              <option value="light">{t.themeLight}</option>
              <option value="dark">{t.themeDark}</option>
            </Select>
          </Row>
          <Row label={t.settingsVibrancy}>
            <Toggle
              label={t.settingsVibrancy}
              checked={draft.native_vibrancy}
              onChange={(v) => apply((c) => ({ ...c, native_vibrancy: v }))}
            />
          </Row>
        </Group>
      </Section>
      <Section>
        <Group>
          <Row
            label={isMac() ? t.settingsAutostart : t.settingsAutostartWin}
            description={t.settingsAutostartDesc}
          >
            <Toggle
              label={isMac() ? t.settingsAutostart : t.settingsAutostartWin}
              checked={draft.autostart}
              onChange={(v) => apply((c) => ({ ...c, autostart: v }))}
            />
          </Row>
        </Group>
      </Section>
      <Section
        title={t.onboardingShortcuts}
        note={
          <>
            {t.hotkeyRecordHint}
            {!shortcutsAreDefault && (
              <>
                {" "}
                <button
                  type="button"
                  className="lt-link lt-link-inline"
                  onClick={() => {
                    setShortcutNote(null);
                    void apply((c) => ({ ...c, shortcuts: defaults }));
                  }}
                >
                  {t.hotkeyRestoreDefaults}
                </button>
              </>
            )}
          </>
        }
      >
        <Group>
          <ShortcutField
            t={t}
            label={t.hotkeyClip}
            value={draft.shortcuts.clipboard_popup}
            other={draft.shortcuts.quick_send}
            error={state.shortcut_errors.clipboard_popup}
            message={shortcutNote?.name === "clipboard_popup" ? shortcutNote.text : null}
            onChange={(combo) => saveShortcut("clipboard_popup", combo)}
          />
          <ShortcutField
            t={t}
            label={t.hotkeySend}
            value={draft.shortcuts.quick_send}
            other={draft.shortcuts.clipboard_popup}
            error={state.shortcut_errors.quick_send}
            message={shortcutNote?.name === "quick_send" ? shortcutNote.text : null}
            onChange={(combo) => saveShortcut("quick_send", combo)}
          />
        </Group>
      </Section>
      {platform === "windows" && (
        <Section>
          <Group>
            <Row
              label={t.settingsWinMenu}
              description={result("winMenu") ?? t.settingsWinMenuDesc}
            >
              <PushButton disabled={winMenu.pending} onClick={() => winMenu.run(true)}>
                {t.winMenuAdd}
              </PushButton>
              <PushButton disabled={winMenu.pending} onClick={() => winMenu.run(false)}>
                {t.winMenuRemove}
              </PushButton>
            </Row>
          </Group>
        </Section>
      )}
    </>
  );
}
