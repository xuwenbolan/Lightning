import { useState } from "react";
import { save } from "@tauri-apps/plugin-dialog";
import { Cloud, DownloadCloud, FileArchive, ShieldCheck, RefreshCw } from "lucide-react";
import { Button, Card, Input, Switch } from "@/components/ui/primitives";
import { api, isTauri, type AppConfig } from "@/lib/tauri";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";

export function SettingsPage({
  locale,
  platform,
  appVersion,
  pendingUpdateVersion,
  config,
  onConfigSaved,
}: {
  locale: SupportedLocale;
  platform: string;
  appVersion: string;
  pendingUpdateVersion: string | null;
  config: AppConfig;
  onConfigSaved: (cfg: AppConfig) => void;
}) {
  const t = dictionaries[locale];
  const [draft, setDraft] = useState<AppConfig>(config);
  const [feedback, setFeedback] = useState<string | null>(null);

  async function handleSave() {
    await api.updateConfig(draft);
    onConfigSaved(draft);
    setFeedback("✅ Saved");
  }

  async function handleTestOpenList() {
    setFeedback("⏳ Testing OpenList...");
    try {
      await api.testOpenList(draft.openlist);
      setFeedback("✅ OpenList WebDAV connected!");
    } catch (e) {
      setFeedback(`❌ ${String(e)}`);
    }
  }

  async function handleExportDiag() {
    if (!isTauri()) return;
    const dest = await save({ defaultPath: "lightning-diagnostics.zip" });
    if (!dest) return;
    const bytes = await api.exportDiagnostics(dest);
    setFeedback(`✅ Exported sanitized diagnostics (${bytes} bytes)`);
  }

  return (
    <div className="space-y-5 pb-8">
      <div className="flex items-center justify-between">
        <h2 className="text-lg font-semibold">{t.settingsTitle}</h2>
        <Button onClick={handleSave}>{t.saveSettingsBtn}</Button>
      </div>
      {feedback && <p className="text-xs text-muted-foreground">{feedback}</p>}

      {/* General & Native */}
      <Card className="space-y-3">
        <h3 className="text-sm font-medium">{t.settingsGeneral}</h3>
        <div className="grid grid-cols-2 gap-3">
          <div>
            <label className="mb-1 block text-xs text-muted-foreground">{t.settingsLanguage}</label>
            <select
              value={draft.locale}
              onChange={(e) => setDraft({ ...draft, locale: e.target.value })}
              className="h-9 w-full rounded-lg border border-input bg-background/70 px-3 text-sm"
            >
              <option value="auto">Auto (System)</option>
              <option value="zh-CN">简体中文</option>
              <option value="en-US">English</option>
            </select>
          </div>
          <div>
            <label className="mb-1 block text-xs text-muted-foreground">{t.settingsTheme}</label>
            <select
              value={draft.theme}
              onChange={(e) => setDraft({ ...draft, theme: e.target.value })}
              className="h-9 w-full rounded-lg border border-input bg-background/70 px-3 text-sm"
            >
              <option value="system">System</option>
              <option value="light">Light</option>
              <option value="dark">Dark</option>
            </select>
          </div>
        </div>

        <div className="flex items-center justify-between text-xs">
          <span>{t.settingsVibrancy}</span>
          <Switch
            checked={draft.native_vibrancy}
            onCheckedChange={(v) => setDraft({ ...draft, native_vibrancy: v })}
          />
        </div>

        {platform === "windows" && (
          <div className="flex items-center justify-between pt-1">
            <span className="text-xs">{t.settingsWinMenu}</span>
            <div className="flex gap-2">
              <Button
                size="sm"
                variant="secondary"
                onClick={() => api.registerWin11ContextMenu(true).then(() => setFeedback("✅ Registered"))}
              >
                Register
              </Button>
              <Button
                size="sm"
                variant="outline"
                onClick={() => api.registerWin11ContextMenu(false).then(() => setFeedback("Removed"))}
              >
                Remove
              </Button>
            </div>
          </div>
        )}
      </Card>

      {/* OpenList WebDAV */}
      <Card className="space-y-3">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2 text-sm font-medium">
            <Cloud className="h-4 w-4 text-primary" /> {t.settingsOpenList}
          </div>
          <Button size="sm" variant="outline" onClick={handleTestOpenList}>
            {t.openlistTestBtn}
          </Button>
        </div>
        <div className="grid grid-cols-1 gap-2.5 md:grid-cols-2">
          <Input
            placeholder="WebDAV URL (https://alist.example.com/dav)"
            value={draft.openlist.endpoint_url}
            onChange={(e) =>
              setDraft({ ...draft, openlist: { ...draft.openlist, endpoint_url: e.target.value } })
            }
          />
          <Input
            placeholder="Base Dir (lightning-drop)"
            value={draft.openlist.base_dir}
            onChange={(e) =>
              setDraft({ ...draft, openlist: { ...draft.openlist, base_dir: e.target.value } })
            }
          />
          <Input
            placeholder="Username"
            value={draft.openlist.username}
            onChange={(e) =>
              setDraft({ ...draft, openlist: { ...draft.openlist, username: e.target.value } })
            }
          />
          <Input
            type="password"
            placeholder="Password / Token"
            value={draft.openlist.password}
            onChange={(e) =>
              setDraft({ ...draft, openlist: { ...draft.openlist, password: e.target.value } })
            }
          />
          <Input
            className="md:col-span-2"
            placeholder="Public Direct Base URL (optional, e.g. https://alist.example.com/d)"
            value={draft.openlist.public_base_url ?? ""}
            onChange={(e) =>
              setDraft({
                ...draft,
                openlist: { ...draft.openlist, public_base_url: e.target.value || null },
              })
            }
          />
        </div>
      </Card>

      {/* Telemetry & Diagnostics */}
      <Card className="space-y-3">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2 text-sm font-medium">
            <ShieldCheck className="h-4 w-4 text-primary" /> {t.settingsTelemetry}
          </div>
          <Switch
            checked={draft.telemetry.enabled}
            onCheckedChange={(v) =>
              setDraft({ ...draft, telemetry: { ...draft.telemetry, enabled: v } })
            }
          />
        </div>
        <p className="text-xs leading-relaxed text-muted-foreground">{t.telemetryDesc}</p>
        <Button size="sm" variant="outline" onClick={handleExportDiag}>
          <FileArchive className="h-3.5 w-3.5" /> {t.exportDiagBtn}
        </Button>
      </Card>

      {/* Silent Updater */}
      <Card className="space-y-3">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2 text-sm font-medium">
            <DownloadCloud className="h-4 w-4 text-primary" /> {t.settingsUpdater} (v{appVersion})
          </div>
          <Switch
            checked={draft.updater.auto_check_and_download}
            onCheckedChange={(v) =>
              setDraft({ ...draft, updater: { ...draft.updater, auto_check_and_download: v } })
            }
          />
        </div>
        <p className="text-xs text-muted-foreground">{t.updaterAuto}</p>
        <div className="grid grid-cols-1 gap-2.5 md:grid-cols-2">
          <Input
            placeholder={t.updaterMirror}
            value={draft.updater.mirror_prefix ?? ""}
            onChange={(e) =>
              setDraft({
                ...draft,
                updater: { ...draft.updater, mirror_prefix: e.target.value || null },
              })
            }
          />
          <Input
            placeholder={t.updaterProxy}
            value={draft.updater.proxy_url ?? ""}
            onChange={(e) =>
              setDraft({
                ...draft,
                updater: { ...draft.updater, proxy_url: e.target.value || null },
              })
            }
          />
        </div>
        <div className="flex gap-2">
          <Button
            size="sm"
            variant="outline"
            onClick={async () => {
              const v = await api.checkForUpdates();
              setFeedback(v ? `⬇️ Downloaded v${v}` : "✅ Up to date");
            }}
          >
            <RefreshCw className="h-3.5 w-3.5" /> {t.updaterCheckBtn}
          </Button>
          {pendingUpdateVersion && (
            <Button size="sm" onClick={() => api.applyPendingUpdate(false)}>
              {t.updaterRestartBtn} (v{pendingUpdateVersion})
            </Button>
          )}
        </div>
      </Card>
    </div>
  );
}
