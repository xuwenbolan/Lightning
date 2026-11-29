import { useLayoutEffect, useState } from "react";
import { Logo } from "@/components/Logo";
import { ErrorText } from "@/components/ErrorText";
import { ShortcutField } from "@/components/ShortcutField";
import {
  Field,
  Group,
  PushButton,
  Row,
  Section,
  Select,
  StatusText,
  Toggle,
} from "@/components/ui/primitives";
import { toProblem, type Problem } from "@/lib/errors";
import { api, type AppConfig, type HotkeyConfig, type LocaleSetting } from "@/lib/tauri";
import { dictionaries, resolveLocale } from "@/lib/i18n";
import { isImeEnter, isMac, keyLabel } from "@/lib/utils";
import { cleanDeviceName, DEVICE_NAME_MAX } from "@/lib/validate";

/**
 * First launch: one short page, like a system setup sheet. Every choice has a sensible
 * default, so "Get Started" works straight away; all of it can be changed later in Settings.
 */
export function Onboarding({
  config,
  onDone,
}: {
  config: AppConfig;
  onDone: (cfg: AppConfig) => void;
}) {
  const [locale, setLocale] = useState<LocaleSetting>(config.locale);
  const [deviceName, setDeviceName] = useState(config.device_name);
  const [autostart, setAutostart] = useState(true);
  const [shortcuts, setShortcuts] = useState<HotkeyConfig>(config.shortcuts);
  const [telemetryEnabled, setTelemetryEnabled] = useState(config.telemetry.enabled);
  const [saving, setSaving] = useState(false);
  const [problem, setProblem] = useState<Problem | null>(null);

  const t = dictionaries[resolveLocale(locale)];

  // The language picked here is not saved until "Get Started", but the page already speaks it.
  useLayoutEffect(() => {
    document.documentElement.lang = resolveLocale(locale);
  }, [locale]);

  async function finish(e: React.FormEvent) {
    e.preventDefault();
    if (saving) return;
    setSaving(true);
    setProblem(null);
    try {
      const updated = await api.completeOnboarding({
        // A name that is blank falls back to the one the system suggested.
        device_name: cleanDeviceName(deviceName) ?? config.device_name,
        locale,
        shortcuts,
        telemetry_enabled: telemetryEnabled,
        autostart,
      });
      onDone(updated);
    } catch (error) {
      setProblem(toProblem(error));
    } finally {
      setSaving(false);
    }
  }

  return (
    <form className="lt-onboard" onSubmit={finish}>
      {/* macOS: room for the traffic lights, and a handle to move the window. */}
      <div className="lt-onboard-drag" data-tauri-drag-region />

      <div className="lt-onboard-scroll">
        <div className="lt-onboard-column lt-appear">
          <header className="lt-onboard-head">
            <Logo size={64} />
            <h1>{t.onboardingWelcome}</h1>
            <p>{t.onboardingSubtitle}</p>
          </header>

          <Section title={t.onboardingDevice}>
            <Group>
              <Row label={t.deviceName}>
                <Field
                  width="md"
                  aria-label={t.deviceName}
                  maxLength={DEVICE_NAME_MAX}
                  value={deviceName}
                  placeholder={config.device_name}
                  onChange={(e) => setDeviceName(e.target.value)}
                  // Return submits the form; the Return that commits an IME composition must not.
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && isImeEnter(e)) e.preventDefault();
                  }}
                />
              </Row>
              <Row label={t.settingsLanguage}>
                <Select
                  aria-label={t.settingsLanguage}
                  value={locale}
                  onChange={(e) => setLocale(e.target.value as LocaleSetting)}
                >
                  <option value="auto">{t.optionAuto}</option>
                  <option value="zh-CN">简体中文</option>
                  <option value="en-US">English</option>
                </Select>
              </Row>
              <Row
                label={isMac() ? t.settingsAutostart : t.settingsAutostartWin}
                description={t.settingsAutostartDesc}
              >
                <Toggle
                  label={isMac() ? t.settingsAutostart : t.settingsAutostartWin}
                  checked={autostart}
                  onChange={setAutostart}
                />
              </Row>
            </Group>
          </Section>

          <Section title={t.onboardingShortcuts} note={t.hotkeyRecordHint}>
            <Group>
              <ShortcutField
                t={t}
                label={t.hotkeyClip}
                value={shortcuts.clipboard_popup}
                other={shortcuts.quick_send}
                onChange={(v) => setShortcuts({ ...shortcuts, clipboard_popup: v })}
              />
              <ShortcutField
                t={t}
                label={t.hotkeySend}
                value={shortcuts.quick_send}
                other={shortcuts.clipboard_popup}
                onChange={(v) => setShortcuts({ ...shortcuts, quick_send: v })}
              />
            </Group>
          </Section>

          <Section title={t.onboardingPrivacy} note={t.telemetryDesc}>
            <Group>
              <Row label={t.settingsTelemetry}>
                <Toggle
                  label={t.settingsTelemetry}
                  checked={telemetryEnabled}
                  onChange={setTelemetryEnabled}
                />
              </Row>
            </Group>
          </Section>
        </div>
      </div>

      <footer className="lt-bottombar">
        <div className="lt-onboard-column lt-onboard-foot">
          {problem ? (
            <ErrorText t={t} problem={problem} />
          ) : (
            <StatusText>{t.onboardingAbout}</StatusText>
          )}
          <PushButton
            type="submit"
            variant="primary"
            size="lg"
            title={keyLabel("Enter")}
            disabled={saving}
          >
            {t.finishOnboarding}
            <span className="lt-kbd">{keyLabel("Enter")}</span>
          </PushButton>
        </div>
      </footer>
    </form>
  );
}
