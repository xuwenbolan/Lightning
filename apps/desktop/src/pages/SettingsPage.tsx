import { useCallback, useEffect, useRef, useState } from "react";
import { isImeEnter, isMac } from "@/lib/utils";
import { open, save as saveDialog } from "@tauri-apps/plugin-dialog";
import {
  Cloud,
  Download,
  FolderDown,
  Hand,
  SlidersHorizontal,
  Wrench,
} from "lucide-react";
import { CopyButton } from "@/components/CopyButton";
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
  Toolbar,
} from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { toProblem, type Problem } from "@/lib/errors";
import { useAction, useLatest } from "@/lib/hooks";
import {
  defaultShortcuts,
  hasProblems,
  rebaseDraft,
  sameConfig,
  settingsProblems,
  settingsToSave,
} from "@/lib/settings";
import {
  api,
  isTauri,
  type AppBootstrapState,
  type AppConfig,
  type ConfigApplied,
  type HotkeyConfig,
  type LocaleSetting,
  type ThemeSetting,
} from "@/lib/tauri";
import { displayCombo, formatBytes } from "@/lib/utils";
import { dictionaries, fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { DEVICE_NAME_MAX, type UrlProblem } from "@/lib/validate";
import { UpdateRow } from "./settings/UpdateRow";

export type SettingsCategory =
  | "general"
  | "files"
  | "openlist"
  | "privacy"
  | "updates"
  | "advanced";
type Category = SettingsCategory;

/** The actions on this page that report a result, each next to its own control. */
type FeedbackKey = "save" | "winMenu" | "openlist" | "diagnostics";
type Feedback = { text: string; tone?: "ok" | "danger" } | { problem: Problem };

type ShortcutName = keyof HotkeyConfig;

/**
 * macOS System Settings model: categories on the left, every change applies immediately.
 * Text fields are saved when they lose focus, on Return, and when the page is left any other
 * way (⌘1…5 does not blur a field), so typed text is never dropped. A field that does not
 * validate says why and is not saved; the rest of the page still is.
 */
export function SettingsPage({
  locale,
  state,
  category,
  onCategoryChange,
  onConfigSaved,
}: {
  locale: SupportedLocale;
  state: AppBootstrapState;
  category: Category;
  onCategoryChange: (category: Category) => void;
  /** The config is saved; `applied` is what the native side made of it (material, shortcuts). */
  onConfigSaved: (cfg: AppConfig, applied: ConfigApplied) => void;
}) {
  const t = dictionaries[locale];
  const { config, platform } = state;
  const [draft, setDraft] = useState<AppConfig>(config);
  const [feedback, setFeedback] = useState<Partial<Record<FeedbackKey, Feedback>>>({});
  const report = (key: FeedbackKey, value: Feedback | undefined) =>
    setFeedback((f) => ({ ...f, [key]: value }));
  const result = (key: FeedbackKey) => {
    const f = feedback[key];
    if (!f) return undefined;
    return "problem" in f ? (
      <ErrorText t={t} problem={f.problem} />
    ) : (
      <StatusText tone={f.tone}>{f.text}</StatusText>
    );
  };

  // A failed save can come from any control on the page, so its message sits above the
  // settings; bring it into view (on every failure, not only the first) in case the control
  // that failed is further down.
  const saveError = useRef<HTMLParagraphElement>(null);
  const saveFailure = feedback.save;
  useEffect(() => {
    if (saveFailure) saveError.current?.scrollIntoView({ block: "nearest" });
  }, [saveFailure]);

  const problems = settingsProblems(draft);
  /** The draft holds text that is not saved: typed and not committed yet, or not valid. */
  const editing = useRef(false);
  // The saved config can change under the page (a save, the revert of a shortcut). Follow it,
  // keeping only the text the user is still typing, so a later save cannot send stale values
  // for everything else.
  const previousConfig = useRef(config);
  useEffect(() => {
    const before = previousConfig.current;
    previousConfig.current = config;
    if (before === config) return;
    setDraft((d) => (editing.current ? rebaseDraft(d, before, config) : config));
  }, [config]);

  const saved = useLatest(config);
  const notifySaved = useLatest(onConfigSaved);
  const persist = useCallback(
    async (next: AppConfig): Promise<ConfigApplied | null> => {
      const sending = settingsToSave(next, saved.current);
      const invalid = hasProblems(settingsProblems(next));
      // Invalid text stays on screen with its message; everything else shows as saved.
      setDraft(invalid ? next : sending);
      try {
        const applied = await api.updateConfig(sending);
        editing.current = invalid;
        // The password went to Rust; the field goes back to "saved" (write-only, S2.3).
        if (sending.openlist.password !== "") {
          setDraft((d) => ({ ...d, openlist: { ...d.openlist, password: "" } }));
        }
        setFeedback((f) => ({ ...f, save: undefined }));
        notifySaved.current(sending, applied);
        return applied;
      } catch (error) {
        // Back to what is really saved, so a value that was refused is not sent again with
        // the next change.
        editing.current = false;
        setDraft(saved.current);
        setFeedback((f) => ({ ...f, save: { problem: toProblem(error) } }));
        return null;
      }
    },
    [saved, notifySaved],
  );

  /** Apply a change right away (switches, pop-ups). */
  const apply = (patch: (c: AppConfig) => AppConfig) => persist(patch(draft));
  /** Edit a text field locally; `commit` saves it. */
  const edit = (patch: (c: AppConfig) => AppConfig) => {
    editing.current = true;
    setDraft(patch(draft));
  };
  const commit = () => {
    if (!sameConfig(settingsToSave(draft, config), config)) void persist(draft);
    else editing.current = hasProblems(problems);
  };
  const textProps = {
    onBlur: commit,
    onKeyDown: (e: React.KeyboardEvent<HTMLInputElement>) => {
      if (e.key === "Enter" && !isImeEnter(e)) e.currentTarget.blur();
    },
  };

  // Leaving the page from the keyboard (⌘1…5, ⌘,) unmounts it without blurring the field
  // being edited: save what is pending on the way out.
  const latest = useLatest({ draft, t });
  useEffect(
    () => () => {
      const sending = settingsToSave(latest.current.draft, saved.current);
      if (sameConfig(sending, saved.current)) return;
      api.updateConfig(sending).then(
        (applied) => notifySaved.current(sending, applied),
        // The page that could show the failure is gone.
        () => announce(latest.current.t.settingsSaveFailed, { urgent: true }),
      );
    },
    [latest, saved, notifySaved],
  );

  const urlMessage = (problem: UrlProblem | null, schemeHint: string) =>
    problem === null ? null : problem === "scheme" ? schemeHint : t.urlInvalid;
  /** A row's description: the problem with its field if there is one, else the usual text. */
  const describe = (problem: string | null, usual?: React.ReactNode) =>
    problem ? <StatusText tone="danger">{problem}</StatusText> : usual;

  // ---- Global shortcuts ----
  const [shortcutNote, setShortcutNote] = useState<{ name: ShortcutName; text: string } | null>(
    null,
  );
  async function saveShortcut(name: ShortcutName, combo: string) {
    const before = config.shortcuts[name];
    const worked = state.shortcut_errors[name] === null;
    setShortcutNote(null);
    const next = { ...draft, shortcuts: { ...draft.shortcuts, [name]: combo } };
    const applied = await persist(next);
    const failure = applied?.shortcut_errors[name];
    if (!failure || !worked || before === combo) return;
    // The system refused the new combination and the old one worked: go back to it, and say
    // what happened, rather than leave a shortcut that looks set and never fires.
    setShortcutNote({
      name,
      text: fmt(failure.kind === "invalid" ? t.hotkeyRevertedInvalid : t.hotkeyRevertedTaken, {
        combo: displayCombo(combo),
      }),
    });
    await persist({ ...next, shortcuts: { ...next.shortcuts, [name]: before } });
  }
  const defaults = defaultShortcuts(platform);
  const shortcutsAreDefault =
    draft.shortcuts.clipboard_popup === defaults.clipboard_popup &&
    draft.shortcuts.quick_send === defaults.quick_send;

  // ---- Actions with a result ----
  const winMenu = useAction(async (enable: boolean) => {
    report("winMenu", undefined);
    try {
      await api.registerWin11ContextMenu(enable);
      report(
        "winMenu",
        enable ? { text: t.winMenuAdded, tone: "ok" } : { text: t.winMenuRemoved },
      );
    } catch (error) {
      report("winMenu", { problem: toProblem(error) });
    }
  });
  const testOpenList = useAction(async () => {
    report("openlist", { text: t.openlistTesting });
    try {
      // What is in the fields now, saved or not: this is how a new account gets checked.
      await api.testOpenList(settingsToSave(draft, config).openlist);
      report("openlist", { text: t.openlistOk, tone: "ok" });
    } catch (error) {
      report("openlist", { problem: toProblem(error) });
    }
  });
  const exportDiagnostics = useAction(async () => {
    if (!isTauri()) return;
    const dest = await saveDialog({ defaultPath: "lightning-diagnostics.zip" });
    if (!dest) return;
    report("diagnostics", { text: t.diagExporting });
    try {
      const bytes = await api.exportDiagnostics(dest);
      report("diagnostics", {
        text: fmt(t.diagExported, { size: formatBytes(bytes) }),
        tone: "ok",
      });
    } catch (error) {
      report("diagnostics", { problem: toProblem(error) });
    }
  });
  // A build that cannot update itself (no signing key, a dev build, Linux) has nothing to set.
  const updatable = state.update.phase !== "unavailable";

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
      <Toolbar title={t.settingsTitle} />

      <div className="lt-split">
        <nav className="lt-split-list" data-width="narrow" aria-label={t.settingsTitle}>
          {categories.map(({ key, label, icon: Icon }) => (
            <button
              key={key}
              type="button"
              className="lt-list-item"
              data-compact="true"
              aria-current={category === key ? "true" : undefined}
              onClick={() => {
                onCategoryChange(key);
                setFeedback({});
              }}
            >
              <Icon strokeWidth={1.75} aria-hidden />
              <span className="lt-truncate">{label}</span>
            </button>
          ))}
        </nav>

        <div className="lt-split-detail">
          <div className="lt-column">
            {feedback.save && (
              <p ref={saveError} className="lt-note lt-note-lead">
                {t.settingsSaveFailed} {result("save")}
              </p>
            )}
            {category === "general" && (
              <>
                <Section>
                  <Group>
                    <Row
                      label={t.deviceName}
                      description={describe(
                        problems.deviceName && t.settingsNameRequired,
                        t.deviceNameDesc,
                      )}
                    >
                      <Field
                        width="md"
                        aria-label={t.deviceName}
                        aria-invalid={problems.deviceName !== null || undefined}
                        maxLength={DEVICE_NAME_MAX}
                        value={draft.device_name}
                        onChange={(e) => edit((c) => ({ ...c, device_name: e.target.value }))}
                        {...textProps}
                      />
                    </Row>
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
                    <Row label={t.notifyReceived} description={t.notifyReceivedDesc}>
                      <Toggle
                        label={t.notifyReceived}
                        checked={draft.notifications.transfer_received}
                        onChange={(v) =>
                          apply((c) => ({ ...c, notifications: { transfer_received: v } }))
                        }
                      />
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
                            {fmt(t.itemsCount, { n })}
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
                  <Row
                    label={t.openlistUrlLabel}
                    description={describe(urlMessage(problems.openlistUrl, t.urlNeedsScheme))}
                  >
                    <Field
                      width="lg"
                      aria-label={t.openlistUrlLabel}
                      aria-invalid={problems.openlistUrl !== null || undefined}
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
                      width="md"
                      aria-label={t.openlistUsername}
                      autoComplete="off"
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
                  <Row
                    label={t.openlistPassword}
                    description={
                      config.openlist.has_password
                        ? t.openlistPasswordSaved
                        : config.openlist.username !== "" && config.openlist.endpoint_url !== ""
                          ? t.openlistPasswordMissing
                          : undefined
                    }
                  >
                    <Field
                      type="password"
                      width="md"
                      aria-label={t.openlistPassword}
                      autoComplete="off"
                      // Write-only: Rust never sends the stored password back, only that
                      // there is one; an empty field keeps it.
                      placeholder={config.openlist.has_password ? "••••••••" : undefined}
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
                      width="md"
                      aria-label={t.openlistBaseDirLabel}
                      placeholder="lightning-drop"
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
                  <Row
                    label={t.openlistPublicUrlLabel}
                    description={describe(
                      urlMessage(problems.openlistSiteUrl, t.urlNeedsScheme),
                      t.openlistPublicUrlDesc,
                    )}
                  >
                    <Field
                      width="md"
                      aria-label={t.openlistPublicUrlLabel}
                      aria-invalid={problems.openlistSiteUrl !== null || undefined}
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
                  <Row label={t.openlistTestLabel} description={result("openlist")}>
                    <PushButton
                      disabled={
                        testOpenList.pending ||
                        problems.openlistUrl !== null ||
                        draft.openlist.endpoint_url.trim() === ""
                      }
                      onClick={() => testOpenList.run()}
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
                  <Row
                    label={t.exportDiagBtn}
                    description={result("diagnostics") ?? t.exportDiagDesc}
                  >
                    <PushButton
                      disabled={exportDiagnostics.pending}
                      onClick={() => exportDiagnostics.run()}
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
                    <UpdateRow
                      t={t}
                      locale={locale}
                      version={state.app_version}
                      update={state.update}
                    />
                    {updatable && (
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
                    )}
                  </Group>
                </Section>
                {updatable && (
                <Section title={t.updaterNetworkTitle}>
                  <Group>
                    <Row
                      label={t.updaterMirrorLabel}
                      description={describe(urlMessage(problems.updaterMirror, t.urlNeedsHttps))}
                    >
                      <Field
                        width="lg"
                        aria-label={t.updaterMirrorLabel}
                        aria-invalid={problems.updaterMirror !== null || undefined}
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
                    <Row
                      label={t.updaterProxyLabel}
                      description={describe(
                        urlMessage(problems.updaterProxy, t.proxyNeedsScheme),
                        t.updaterProxyDesc,
                      )}
                    >
                      <Field
                        width="lg"
                        aria-label={t.updaterProxyLabel}
                        aria-invalid={problems.updaterProxy !== null || undefined}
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
                )}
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
                    <Row
                      label={t.relayUrl}
                      description={describe(
                        urlMessage(problems.relayUrl, t.urlNeedsScheme),
                        t.relayUrlDesc,
                      )}
                    >
                      <Field
                        width="lg"
                        aria-label={t.relayUrl}
                        aria-invalid={problems.relayUrl !== null || undefined}
                        placeholder={t.optional}
                        value={draft.network.custom_relay_url ?? ""}
                        onChange={(e) =>
                          edit((c) => ({
                            ...c,
                            network: { ...c.network, custom_relay_url: e.target.value || null },
                          }))
                        }
                        {...textProps}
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
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

function NodeIdRow({ t, nodeId }: { t: Dictionary; nodeId: string }) {
  return (
    <Row label={t.deviceIdLabel}>
      <span className="lt-value">{nodeId}</span>
      <CopyButton t={t} value={nodeId} />
    </Row>
  );
}
