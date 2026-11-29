import React, { useState } from "react";
import { ShieldCheck, Keyboard, Globe } from "lucide-react";
import { Logo } from "@/components/Logo";
import { Button, Card, Input, Switch } from "@/components/ui/primitives";
import { api, type AppConfig, type HotkeyConfig } from "@/lib/tauri";
import { dictionaries, resolveLocale } from "@/lib/i18n";

function formatKeyCombo(e: React.KeyboardEvent<HTMLInputElement>): string | null {
  e.preventDefault();
  const mods: string[] = [];
  if (e.ctrlKey) mods.push("Ctrl");
  if (e.metaKey) mods.push("Cmd");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  const key = e.key.length === 1 ? e.key.toUpperCase() : e.key;
  if (["Control", "Shift", "Alt", "Meta"].includes(key)) return null;
  if (mods.length === 0) return null;
  return [...mods, key].join("+");
}

export function Onboarding({
  config,
  onDone,
}: {
  config: AppConfig;
  onDone: (cfg: AppConfig) => void;
}) {
  const [locale, setLocale] = useState(config.locale);
  const [deviceName, setDeviceName] = useState(config.device_name);
  const [shortcuts, setShortcuts] = useState<HotkeyConfig>(config.shortcuts);
  const [telemetryEnabled, setTelemetryEnabled] = useState(config.telemetry.enabled);
  const [saving, setSaving] = useState(false);

  const t = dictionaries[resolveLocale(locale)];

  async function finish() {
    setSaving(true);
    try {
      const updated = await api.completeOnboarding({
        device_name: deviceName.trim() || config.device_name,
        locale,
        shortcuts,
        telemetry_enabled: telemetryEnabled,
      });
      onDone(updated);
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="native-shell flex min-h-screen items-center justify-center p-6">
      <div className="w-full max-w-xl space-y-4">
        <div className="flex items-center gap-3">
          <Logo size={44} />
          <div>
            <h1 className="text-xl font-semibold tracking-tight">{t.onboardingWelcome}</h1>
            <p className="text-xs text-muted-foreground">{t.onboardingSubtitle}</p>
          </div>
        </div>

        <Card className="space-y-3">
          <div className="flex items-center gap-2 text-sm font-medium">
            <Globe className="h-4 w-4 text-primary" />
            {t.onboardingStep1}
          </div>
          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className="mb-1 block text-xs text-muted-foreground">{t.settingsLanguage}</label>
              <select
                value={locale}
                onChange={(e) => setLocale(e.target.value)}
                className="h-9 w-full rounded-lg border border-input bg-background/70 px-3 text-sm"
              >
                <option value="auto">{t.optionAuto}</option>
                <option value="zh-CN">简体中文</option>
                <option value="en-US">English</option>
              </select>
            </div>
            <div>
              <label className="mb-1 block text-xs text-muted-foreground">{t.deviceName}</label>
              <Input value={deviceName} onChange={(e) => setDeviceName(e.target.value)} />
            </div>
          </div>
        </Card>

        <Card className="space-y-3">
          <div className="flex items-center gap-2 text-sm font-medium">
            <Keyboard className="h-4 w-4 text-primary" />
            {t.onboardingStep2}
          </div>
          <p className="text-xs text-muted-foreground">{t.hotkeyRecordHint}</p>
          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className="mb-1 block text-xs text-muted-foreground">{t.hotkeyClip}</label>
              <Input
                readOnly
                value={shortcuts.clipboard_popup}
                onKeyDown={(e) => {
                  const combo = formatKeyCombo(e);
                  if (combo) setShortcuts({ ...shortcuts, clipboard_popup: combo });
                }}
              />
            </div>
            <div>
              <label className="mb-1 block text-xs text-muted-foreground">{t.hotkeySend}</label>
              <Input
                readOnly
                value={shortcuts.quick_send}
                onKeyDown={(e) => {
                  const combo = formatKeyCombo(e);
                  if (combo) setShortcuts({ ...shortcuts, quick_send: combo });
                }}
              />
            </div>
          </div>
        </Card>

        <Card className="space-y-2">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 text-sm font-medium">
              <ShieldCheck className="h-4 w-4 text-primary" />
              {t.onboardingStep3}
            </div>
            <Switch checked={telemetryEnabled} onCheckedChange={setTelemetryEnabled} />
          </div>
          <p className="text-xs leading-relaxed text-muted-foreground">{t.telemetryDesc}</p>
        </Card>

        <Button className="w-full" onClick={finish} disabled={saving}>
          {t.finishOnboarding}
        </Button>
      </div>
    </div>
  );
}
