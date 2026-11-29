import { useState } from "react";
import { isMac } from "@/lib/utils";
import { open, save as saveDialog } from "@tauri-apps/plugin-dialog";
import {
  Check,
  Cloud,
  Copy,
  Download,
  FolderDown,
  Hand,
  RefreshCw,
  SlidersHorizontal,
  Wrench,
} from "lucide-react";
import {
  Field,
  Group,
  IconButton,
  PushButton,
  Row,
  Section,
  ShortcutRecorder,
  Select,
  Toggle,
  Toolbar,
} from "@/components/ui/primitives";
import { api, isTauri, type AppConfig } from "@/lib/tauri";
import { formatBytes } from "@/lib/utils";
import { dictionaries, type Dictionary, type SupportedLocale } from "@/lib/i18n";

type Category = "general" | "files" | "openlist" | "privacy" | "updates" | "advanced";

/**
 * macOS System Settings model: categories on the left, every change applies immediately.
 * Text fields commit when they lose focus (or on Return), so typing never saves half a value.
 */
export function SettingsPage({
  locale,
  platform,
  appVersion,
  nodeId,
  pendingUpdateVersion,
  config,
  onConfigSaved,
}: {
  locale: SupportedLocale;
  platform: string;
  appVersion: string;
  nodeId: string;
  pendingUpdateVersion: string | null;
  config: AppConfig;
  onConfigSaved: (cfg: AppConfig) => void;
}) {
  const t = dictionaries[locale];
  const [category, setCategory] = useState<Category>("general");
  const [draft, setDraft] = useState<AppConfig>(config);
  const [status, setStatus] = useState<{ text: string; error?: boolean } | null>(null);

  async function persist(next: AppConfig) {
    const previous = draft;
    setDraft(next);
    try {
      await api.updateConfig(next);
      onConfigSaved(next);
    } catch (e) {
      setDraft(previous);
      setStatus({ text: t.errorPrefix.replace("{msg}", String(e)), error: true });
    }
  }
  /** Apply a change right away (switches, pop-ups). */
  const apply = (patch: (c: AppConfig) => AppConfig) => persist(patch(draft));
  /** Edit a text field locally; `commit` saves it. */
  const edit = (patch: (c: AppConfig) => AppConfig) => setDraft(patch(draft));
  const commit = () => {
    if (JSON.stringify(draft) !== JSON.stringify(config)) persist(draft);
  };
  const textProps = {
    onBlur: commit,
    onKeyDown: (e: React.KeyboardEvent<HTMLInputElement>) => {
      if (e.key === "Enter") e.currentTarget.blur();
    },
  };

  const categories: { key: Category; label: string; icon: typeof Wrench }[] = [
    { key: "general", label: t.settingsGeneral, icon: SlidersHorizontal },
    { key: "files", label: t.settingsFiles, icon: FolderDown },
    { key: "openlist", label: t.settingsOpenList, icon: Cloud },
    { key: "privacy", label: t.settingsPrivacy, icon: Hand },
    { key: "updates", label: t.settingsUpdater, icon: Download },
    { key: "advanced", label: t.settingsAdvanced, icon: Wrench },
  ];

  return (
    <div className="lt-page">
      <Toolbar title={t.settingsTitle}>
        <span
          className="lt-small lt-truncate"
          style={{ color: status?.error ? "var(--danger)" : "var(--label-2)" }}
        >
          {status?.text}
        </span>
      </Toolbar>

      <div className="lt-split" style={{ borderTop: "var(--hl) solid var(--hair)" }}>
        <nav className="lt-split-list" data-width="narrow" style={{ paddingTop: 10 }}>
          {categories.map(({ key, label, icon: Icon }) => (
            <button
              key={key}
              type="button"
              className="lt-list-item"
              data-compact="true"
              aria-selected={category === key}
              onClick={() => {
                setCategory(key);
                setStatus(null);
              }}
            >
              <Icon strokeWidth={1.75} />
              <span className="lt-truncate">{label}</span>
            </button>
          ))}
        </nav>

        <div className="lt-split-detail" style={{ paddingTop: 18 }}>
          <div className="lt-column">
            {category === "general" && (
              <>
                <Section>
                  <Group>
                    <Row label={t.deviceName} description={t.deviceNameDesc}>
                      <Field
                        style={{ width: 200 }}
                        value={draft.device_name}
                        onChange={(e) => edit((c) => ({ ...c, device_name: e.target.value }))}
                        {...textProps}
                      />
                    </Row>
                    <Row label={t.settingsLanguage}>
                      <Select
                        aria-label={t.settingsLanguage}
                        value={draft.locale}
                        onChange={(e) => apply((c) => ({ ...c, locale: e.target.value }))}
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
                        onChange={(e) => apply((c) => ({ ...c, theme: e.target.value }))}
                      >
                        <option value="system">{t.optionAuto}</option>
                        <option value="light">{t.themeLight}</option>
                        <option value="dark">{t.themeDark}</option>
                      </Select>
                    </Row>
                    <Row label={t.settingsVibrancy} description={t.restartToApply}>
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
                <Section title={t.onboardingShortcuts} note={t.hotkeyRecordHint}>
                  <Group>
                    <Row label={t.hotkeyClip}>
                      <ShortcutRecorder
                        label={t.hotkeyClip}
                        prompt={t.hotkeyPress}
                        value={draft.shortcuts.clipboard_popup}
                        onChange={(v) =>
                          apply((c) => ({
                            ...c,
                            shortcuts: { ...c.shortcuts, clipboard_popup: v },
                          }))
                        }
                      />
                    </Row>
                    <Row label={t.hotkeySend}>
                      <ShortcutRecorder
                        label={t.hotkeySend}
                        prompt={t.hotkeyPress}
                        value={draft.shortcuts.quick_send}
                        onChange={(v) =>
                          apply((c) => ({ ...c, shortcuts: { ...c.shortcuts, quick_send: v } }))
                        }
                      />
                    </Row>
                  </Group>
                </Section>
                {platform === "windows" && (
                  <Section>
                    <Group>
                      <Row label={t.settingsWinMenu}>
                        <PushButton
                          onClick={() =>
                            api
                              .registerWin11ContextMenu(true)
                              .then(() => setStatus({ text: t.winMenuAdded }))
                          }
                        >
                          {t.winMenuAdd}
                        </PushButton>
                        <PushButton
                          onClick={() =>
                            api
                              .registerWin11ContextMenu(false)
                              .then(() => setStatus({ text: t.winMenuRemoved }))
                          }
                        >
                          {t.winMenuRemove}
                        </PushButton>
                      </Row>
                    </Group>
                  </Section>
                )}
              </>
            )}

            {category === "files" && (
              <>
                <Section>
                  <Group>
                    <Row label={t.downloadFolder} description={draft.download_dir}>
                      <PushButton
                        onClick={async () => {
                          if (!isTauri()) return;
                          const dir = await open({
                            directory: true,
                            defaultPath: draft.download_dir,
                          });
                          if (typeof dir === "string") apply((c) => ({ ...c, download_dir: dir }));
                        }}
                      >
                        {t.changeFolder}
                      </PushButton>
                    </Row>
                  </Group>
                </Section>
                <Section>
                  <Group>
                    <Row label={t.clipboardRecord} description={t.clipboardRecordDesc}>
                      <Toggle
                        label={t.clipboardRecord}
                        checked={draft.clipboard.enabled}
                        onChange={(v) =>
                          apply((c) => ({ ...c, clipboard: { ...c.clipboard, enabled: v } }))
                        }
                      />
                    </Row>
                    <Row label={t.clipboardSync} description={t.clipboardSyncDesc}>
                      <Toggle
                        label={t.clipboardSync}
                        checked={
                          draft.clipboard.enabled && draft.clipboard.sync_with_trusted_devices
                        }
                        disabled={!draft.clipboard.enabled}
                        onChange={(v) =>
                          apply((c) => ({
                            ...c,
                            clipboard: { ...c.clipboard, sync_with_trusted_devices: v },
                          }))
                        }
                      />
                    </Row>
                    <Row label={t.clipboardHistoryLimit} description={t.clipboardHistoryLimitDesc}>
                      <Select
                        aria-label={t.clipboardHistoryLimit}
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
                            {t.itemsCount.replace("{n}", String(n))}
                          </option>
                        ))}
                      </Select>
                    </Row>
                  </Group>
                </Section>
              </>
            )}

            {category === "openlist" && (
              <Section note={t.settingsOpenListDesc}>
                <Group>
                  <Row label={t.openlistUrlLabel}>
                    <Field
                      style={{ width: 260 }}
                      placeholder="https://pan.example.com/dav"
                      value={draft.openlist.endpoint_url}
                      onChange={(e) =>
                        edit((c) => ({
                          ...c,
                          openlist: { ...c.openlist, endpoint_url: e.target.value },
                        }))
                      }
                      {...textProps}
                    />
                  </Row>
                  <Row label={t.openlistUsername}>
                    <Field
                      style={{ width: 200 }}
                      value={draft.openlist.username}
                      onChange={(e) =>
                        edit((c) => ({
                          ...c,
                          openlist: { ...c.openlist, username: e.target.value },
                        }))
                      }
                      {...textProps}
                    />
                  </Row>
                  <Row label={t.openlistPassword}>
                    <Field
                      type="password"
                      style={{ width: 200 }}
                      value={draft.openlist.password}
                      onChange={(e) =>
                        edit((c) => ({
                          ...c,
                          openlist: { ...c.openlist, password: e.target.value },
                        }))
                      }
                      {...textProps}
                    />
                  </Row>
                  <Row label={t.openlistBaseDirLabel}>
                    <Field
                      style={{ width: 200 }}
                      placeholder="lightning"
                      value={draft.openlist.base_dir}
                      onChange={(e) =>
                        edit((c) => ({
                          ...c,
                          openlist: { ...c.openlist, base_dir: e.target.value },
                        }))
                      }
                      {...textProps}
                    />
                  </Row>
                  <Row label={t.openlistPublicUrlLabel} description={t.openlistPublicUrlDesc}>
                    <Field
                      style={{ width: 220 }}
                      placeholder={t.optional}
                      value={draft.openlist.public_base_url ?? ""}
                      onChange={(e) =>
                        edit((c) => ({
                          ...c,
                          openlist: { ...c.openlist, public_base_url: e.target.value || null },
                        }))
                      }
                      {...textProps}
                    />
                  </Row>
                  <Row label={t.openlistTestLabel}>
                    <PushButton
                      onClick={async () => {
                        setStatus({ text: t.openlistTesting });
                        try {
                          await api.testOpenList(draft.openlist);
                          setStatus({ text: t.openlistOk });
                        } catch (e) {
                          setStatus({
                            text: t.errorPrefix.replace("{msg}", String(e)),
                            error: true,
                          });
                        }
                      }}
                    >
                      {t.openlistTestBtn}
                    </PushButton>
                  </Row>
                </Group>
              </Section>
            )}

            {category === "privacy" && (
              <Section note={t.telemetryDesc}>
                <Group>
                  <Row label={t.settingsTelemetry}>
                    <Toggle
                      label={t.settingsTelemetry}
                      checked={draft.telemetry.enabled}
                      onChange={(v) =>
                        apply((c) => ({ ...c, telemetry: { ...c.telemetry, enabled: v } }))
                      }
                    />
                  </Row>
                  <Row label={t.exportDiagBtn} description={t.exportDiagDesc}>
                    <PushButton
                      onClick={async () => {
                        if (!isTauri()) return;
                        const dest = await saveDialog({ defaultPath: "lightning-diagnostics.zip" });
                        if (!dest) return;
                        const bytes = await api.exportDiagnostics(dest);
                        setStatus({ text: t.diagExported.replace("{size}", formatBytes(bytes)) });
                      }}
                    >
                      {t.exportBtn}
                    </PushButton>
                  </Row>
                </Group>
              </Section>
            )}

            {category === "updates" && (
              <>
                <Section>
                  <Group>
                    <Row label={t.currentVersion.replace("{v}", appVersion)}>
                      {pendingUpdateVersion ? (
                        <PushButton variant="primary" onClick={() => api.applyPendingUpdate(false)}>
                          {t.updaterRestartBtn.replace("{v}", pendingUpdateVersion)}
                        </PushButton>
                      ) : (
                        <PushButton
                          onClick={async () => {
                            setStatus({ text: t.updaterChecking });
                            try {
                              const v = await api.checkForUpdates();
                              setStatus({
                                text: v ? t.updaterDownloaded.replace("{v}", v) : t.updaterUpToDate,
                              });
                            } catch (e) {
                              setStatus({
                                text: t.errorPrefix.replace("{msg}", String(e)),
                                error: true,
                              });
                            }
                          }}
                        >
                          <RefreshCw className="h-3.5 w-3.5" />
                          {t.updaterCheckBtn}
                        </PushButton>
                      )}
                    </Row>
                    <Row label={t.updaterAutoLabel} description={t.updaterAuto}>
                      <Toggle
                        label={t.updaterAutoLabel}
                        checked={draft.updater.auto_check_and_download}
                        onChange={(v) =>
                          apply((c) => ({
                            ...c,
                            updater: { ...c.updater, auto_check_and_download: v },
                          }))
                        }
                      />
                    </Row>
                  </Group>
                </Section>
                <Section title={t.updaterNetworkTitle}>
                  <Group>
                    <Row label={t.updaterMirrorLabel}>
                      <Field
                        style={{ width: 240 }}
                        placeholder={t.optional}
                        value={draft.updater.mirror_prefix ?? ""}
                        onChange={(e) =>
                          edit((c) => ({
                            ...c,
                            updater: { ...c.updater, mirror_prefix: e.target.value || null },
                          }))
                        }
                        {...textProps}
                      />
                    </Row>
                    <Row label={t.updaterProxyLabel} description={t.updaterProxyDesc}>
                      <Field
                        style={{ width: 240 }}
                        placeholder={t.optional}
                        value={draft.updater.proxy_url ?? ""}
                        onChange={(e) =>
                          edit((c) => ({
                            ...c,
                            updater: { ...c.updater, proxy_url: e.target.value || null },
                          }))
                        }
                        {...textProps}
                      />
                    </Row>
                  </Group>
                </Section>
              </>
            )}

            {category === "advanced" && (
              <>
                <Section title={t.advancedNetwork} note={t.restartToApply}>
                  <Group>
                    <Row label={t.bridgeEnabled} description={t.bridgeEnabledDesc}>
                      <Toggle
                        label={t.bridgeEnabled}
                        checked={draft.bridge.enabled}
                        onChange={(v) =>
                          apply((c) => ({ ...c, bridge: { ...c.bridge, enabled: v } }))
                        }
                      />
                    </Row>
                    <Row label={t.bridgeMdns} description={t.bridgeMdnsDesc}>
                      <Toggle
                        label={t.bridgeMdns}
                        checked={draft.bridge.enable_mdns}
                        onChange={(v) =>
                          apply((c) => ({ ...c, bridge: { ...c.bridge, enable_mdns: v } }))
                        }
                      />
                    </Row>
                    <Row label={t.relayUrl} description={t.relayUrlDesc}>
                      <Field
                        style={{ width: 220 }}
                        placeholder={t.optional}
                        value={draft.network.custom_relay_url ?? ""}
                        onChange={(e) =>
                          edit((c) => ({
                            ...c,
                            network: { custom_relay_url: e.target.value || null },
                          }))
                        }
                        {...textProps}
                      />
                    </Row>
                  </Group>
                </Section>
                <Section title={t.advancedIdentity}>
                  <Group>
                    <NodeIdRow t={t} nodeId={nodeId} />
                  </Group>
                </Section>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

function NodeIdRow({ t, nodeId }: { t: Dictionary; nodeId: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <Row label={t.deviceIdLabel}>
      <span className="lt-mono lt-secondary lt-truncate lt-selectable" style={{ maxWidth: 240 }}>
        {nodeId}
      </span>
      <IconButton
        aria-label={t.copyValue}
        title={copied ? t.copied : t.copyValue}
        onClick={async () => {
          await navigator.clipboard.writeText(nodeId);
          setCopied(true);
          setTimeout(() => setCopied(false), 1400);
        }}
      >
        {copied ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
      </IconButton>
    </Row>
  );
}
