import { useState } from "react";
import { Logo } from "@/components/Logo";
import {
  Field,
  Group,
  PushButton,
  Row,
  Section,
  Select,
  ShortcutRecorder,
  Toggle,
} from "@/components/ui/primitives";
import { api, type AppConfig, type HotkeyConfig } from "@/lib/tauri";
import { dictionaries, resolveLocale } from "@/lib/i18n";
import { isMac } from "@/lib/utils";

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
  const [locale, setLocale] = useState(config.locale);
  const [deviceName, setDeviceName] = useState(config.device_name);
  const [autostart, setAutostart] = useState(true);
  const [shortcuts, setShortcuts] = useState<HotkeyConfig>(config.shortcuts);
  const [telemetryEnabled, setTelemetryEnabled] = useState(config.telemetry.enabled);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const t = dictionaries[resolveLocale(locale)];

  async function finish(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    setError(null);
    try {
      const updated = await api.completeOnboarding({
        device_name: deviceName.trim() || config.device_name,
        locale,
        shortcuts,
        telemetry_enabled: telemetryEnabled,
        autostart,
      });
      onDone(updated);
    } catch (err) {
      setError(t.errorPrefix.replace("{msg}", String(err)));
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
                  style={{ width: 200 }}
                  value={deviceName}
                  placeholder={config.device_name}
                  onChange={(e) => setDeviceName(e.target.value)}
                />
              </Row>
              <Row label={t.settingsLanguage}>
                <Select
                  aria-label={t.settingsLanguage}
                  value={locale}
                  onChange={(e) => setLocale(e.target.value)}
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
              <Row label={t.hotkeyClip}>
                <ShortcutRecorder
                  label={t.hotkeyClip}
                  prompt={t.hotkeyPress}
                  value={shortcuts.clipboard_popup}
                  onChange={(v) => setShortcuts({ ...shortcuts, clipboard_popup: v })}
                />
              </Row>
              <Row label={t.hotkeySend}>
                <ShortcutRecorder
                  label={t.hotkeySend}
                  prompt={t.hotkeyPress}
                  value={shortcuts.quick_send}
                  onChange={(v) => setShortcuts({ ...shortcuts, quick_send: v })}
                />
              </Row>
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
          <span
            className="lt-small lt-truncate"
            style={{ color: error ? "var(--danger)" : "var(--label-2)" }}
          >
            {error ?? t.onboardingAbout}
          </span>
          <PushButton
            type="submit"
            variant="primary"
            size="lg"
            title={isMac() ? "↩" : "Enter"}
            disabled={saving}
          >
            {t.finishOnboarding}
            <span className="lt-kbd">{isMac() ? "↩" : "Enter"}</span>
          </PushButton>
        </div>
      </footer>
    </form>
  );
}
