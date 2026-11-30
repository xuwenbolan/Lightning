import { useCallback, useEffect, useRef, useState } from "react";
import { isImeEnter } from "@/lib/utils";
import { save as saveDialog } from "@tauri-apps/plugin-dialog";
import {
  Clipboard,
  Cloud,
  Download,
  FolderDown,
  Globe,
  Hand,
  SlidersHorizontal,
  Wrench,
} from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { StatusText, Toolbar } from "@/components/ui/primitives";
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
  type StorageConfig,
} from "@/lib/tauri";
import { displayCombo, formatBytes } from "@/lib/utils";
import { dictionaries, fmt, type SupportedLocale } from "@/lib/i18n";
import { type UrlProblem } from "@/lib/validate";
import { AdvancedSection } from "./settings/AdvancedSection";
import { ClipboardSection } from "./settings/ClipboardSection";
import { fieldFor, fieldOf } from "./settings/fields";
import { GeneralSection } from "./settings/GeneralSection";
import { NetworkSection } from "./settings/NetworkSection";
import { PrivacySection } from "./settings/PrivacySection";
import { ReceivingSection } from "./settings/ReceivingSection";
import type { FeedbackKey, SectionContext, ShortcutName } from "./settings/shared";
import { StorageSection } from "./settings/StorageSection";
import { UpdatesSection } from "./settings/UpdatesSection";

export type SettingsCategory =
  | "general"
  | "files"
  | "clipboard"
  | "network"
  | "storage"
  | "privacy"
  | "updates"
  | "advanced";
type Category = SettingsCategory;

type Feedback = { text: string; tone?: "ok" | "danger" } | { problem: Problem };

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
  onStorageSaved,
}: {
  locale: SupportedLocale;
  state: AppBootstrapState;
  category: Category;
  onCategoryChange: (category: Category) => void;
  /** The config is saved; `applied` is what the native side made of it (material, shortcuts). */
  onConfigSaved: (cfg: AppConfig, applied: ConfigApplied) => void;
  /** The storage backends were saved (by their own commands, not with the config). */
  onStorageSaved?: (storage: StorageConfig) => void;
}) {
  const t = dictionaries[locale];
  const { config, platform } = state;
  const [draft, setDraft] = useState<AppConfig>(config);
  const [feedback, setFeedback] = useState<Partial<Record<FeedbackKey, Feedback>>>({});
  /** The setting the last refused save named (`AppError.field`), shown under its field. */
  const [refused, setRefused] = useState<{ key: string; problem: Problem } | null>(null);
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
        setFeedback((f) => ({ ...f, save: undefined }));
        setRefused(null);
        notifySaved.current(sending, applied);
        return applied;
      } catch (error) {
        // Back to what is really saved, so a value that was refused is not sent again with
        // the next change.
        editing.current = false;
        setDraft(saved.current);
        const problem = toProblem(error);
        setFeedback((f) => ({ ...f, save: { problem } }));
        const key = fieldOf(error);
        setRefused(key ? { key, problem } : null);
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

  const fieldError = (key: string) =>
    refused?.key === key ? <ErrorText t={t} problem={refused.problem} /> : null;
  // A refused setting in another category: the message above says so and leads there.
  const refusedField = fieldFor(refused?.key ?? null);

  const section: SectionContext = {
    t,
    draft,
    problems,
    apply,
    edit,
    textProps,
    describe,
    urlMessage,
    result,
    fieldError,
  };

  const categories: { key: Category; label: string; icon: typeof Wrench }[] = [
    { key: "general", label: t.settingsGeneral, icon: SlidersHorizontal },
    { key: "files", label: t.settingsFiles, icon: FolderDown },
    { key: "clipboard", label: t.settingsClipboard, icon: Clipboard },
    { key: "network", label: t.settingsNetwork, icon: Globe },
    { key: "storage", label: t.settingsStorage, icon: Cloud },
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
                setRefused(null);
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
                {refusedField && refusedField.category !== category && (
                  <>
                    {" "}
                    <button
                      type="button"
                      className="lt-link lt-link-inline"
                      onClick={() => {
                        onCategoryChange(refusedField.category);
                        requestAnimationFrame(() =>
                          document.getElementById(refusedField.id)?.focus(),
                        );
                      }}
                    >
                      {t.settingsShowField}
                    </button>
                  </>
                )}
              </p>
            )}
            {category === "general" && (
              <GeneralSection
                {...section}
                state={state}
                platform={platform}
                shortcutNote={shortcutNote}
                setShortcutNote={setShortcutNote}
                saveShortcut={saveShortcut}
                defaults={defaults}
                shortcutsAreDefault={shortcutsAreDefault}
                winMenu={winMenu}
              />
            )}

            {category === "files" && <ReceivingSection {...section} />}

            {category === "clipboard" && <ClipboardSection {...section} />}

            {category === "network" && (
              <NetworkSection {...section} saved={config} platform={platform} />
            )}

            {category === "storage" && <StorageSection t={t} onStorageSaved={onStorageSaved} />}

            {category === "privacy" && <PrivacySection {...section} exportDiagnostics={exportDiagnostics} />}

            {category === "updates" && (
              <UpdatesSection {...section} locale={locale} state={state} updatable={updatable} />
            )}

            {category === "advanced" && <AdvancedSection {...section} state={state} />}
          </div>
        </div>
      </div>
    </div>
  );
}
