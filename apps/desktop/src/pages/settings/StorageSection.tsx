import { useEffect, useRef, useState } from "react";
import { Plus } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import {
  ConfirmButton,
  Field,
  Group,
  PushButton,
  Row,
  Section,
  Select,
  StatusText,
  Toggle,
} from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { toProblem, type Problem } from "@/lib/errors";
import { useAction, useLatest } from "@/lib/hooks";
import { isImeEnter } from "@/lib/utils";
import { fmt, type Dictionary } from "@/lib/i18n";
import {
  api,
  NEW_STORAGE_ID,
  type StorageBackendConfig,
  type StorageBackendView,
  type StorageConfig,
  type StorageKind,
  type StorageSettings,
} from "@/lib/tauri";
import { PROXY_SCHEMES, urlProblem, type UrlProblem } from "@/lib/validate";
import { secretPlace } from "./NetworkSection";
import { storageName } from "./storage-names";

const EMPTY: StorageBackendConfig = {
  id: NEW_STORAGE_ID,
  kind: "openlist",
  label: "",
  endpoint_url: "",
  username: "",
  base_dir: "lightning-drop",
  site_url: null,
};

const configOf = (settings: StorageSettings): StorageConfig => ({
  default: settings.default,
  backends: settings.backends.map(({ has_password: _, ...config }) => config),
});

const withoutPassword = ({ has_password: _, ...config }: StorageBackendView) => config;

/** Text trimmed and empty optional values unset, as Rust would store them. */
function cleaned(draft: StorageBackendConfig): StorageBackendConfig {
  return {
    ...draft,
    label: draft.label.trim(),
    endpoint_url: draft.endpoint_url.trim(),
    username: draft.username.trim(),
    base_dir: draft.base_dir.trim(),
    site_url: draft.kind === "openlist" ? draft.site_url?.trim() || null : null,
    proxy_url: draft.proxy_url?.trim() || null,
  };
}

const same = (a: StorageBackendConfig, b: StorageBackendConfig) =>
  JSON.stringify(cleaned(a)) === JSON.stringify(cleaned(b));

type Result = { text: string; tone?: "ok" | "danger" } | { problem: Problem };

/**
 * Settings > Cloud Storage. One storage reads as before: its form, right here. With more than
 * one (or while adding another) a list comes first: each storage by name, the one cloud drop
 * uses marked, any other one a click away from being used instead; the form below edits the
 * one selected. Passwords are write-only: they go to the system keychain through Rust, and the
 * page only learns whether one is stored.
 */
export function StorageSection({
  t,
  onStorageSaved,
}: {
  t: Dictionary;
  onStorageSaved?: (storage: StorageConfig) => void;
}) {
  const [settings, setSettings] = useState<StorageSettings | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [loadProblem, setLoadProblem] = useState<Problem | null>(null);
  const [listProblem, setListProblem] = useState<Problem | null>(null);
  const notify = useLatest(onStorageSaved);

  useEffect(() => {
    let live = true;
    api.storageSettings().then(
      (loaded) => {
        if (!live) return;
        setSettings(loaded);
        setSelected(loaded.default ?? loaded.backends[0]?.id ?? NEW_STORAGE_ID);
      },
      (error) => live && setLoadProblem(toProblem(error)),
    );
    return () => {
      live = false;
    };
  }, []);

  const changed = (after: StorageSettings) => {
    setSettings(after);
    setListProblem(null);
    notify.current?.(configOf(after));
  };

  const makeDefault = useAction(async (backend: StorageBackendView) => {
    try {
      const after = await api.saveStorageBackend(withoutPassword(backend), null, true);
      changed(after);
      announce(fmt(t.storageMakeDefaultFor, { name: storageName(t, backend) }));
    } catch (error) {
      setListProblem(toProblem(error));
    }
  });

  if (!settings) {
    return (
      <Section note={t.settingsStorageDesc}>
        {loadProblem && (
          <p className="lt-note lt-note-lead">
            <ErrorText t={t} problem={loadProblem} />
          </p>
        )}
      </Section>
    );
  }

  const backends = settings.backends;
  const current = backends.find((b) => b.id === selected) ?? null;
  const adding = current === null;
  const showList = backends.length > 1 || (adding && backends.length > 0);

  return (
    <>
      {showList && (
        <Section
          title={t.storageListTitle}
          note={listProblem ? <ErrorText t={t} problem={listProblem} /> : undefined}
        >
          <Group>
            {backends.map((backend) => {
              const isDefault = backend.id === settings.default;
              const name = storageName(t, backend);
              return (
                <Row
                  key={backend.id}
                  className="lt-storage-item"
                  data-current={backend.id === selected || undefined}
                  label={
                    <button
                      type="button"
                      className="lt-storage-pick lt-truncate"
                      aria-pressed={backend.id === selected}
                      title={name}
                      onClick={() => setSelected(backend.id)}
                    >
                      {name}
                    </button>
                  }
                  description={
                    backend.kind === "webdav" ? t.storageWebdavShort : t.storageOpenlistShort
                  }
                >
                  {isDefault ? (
                    <span className="lt-secondary">{t.storageUsedForDrop}</span>
                  ) : (
                    <PushButton
                      aria-label={fmt(t.storageMakeDefaultFor, { name })}
                      disabled={makeDefault.pending || backend.endpoint_url === ""}
                      onClick={() => makeDefault.run(backend)}
                    >
                      {t.storageMakeDefault}
                    </PushButton>
                  )}
                </Row>
              );
            })}
            {adding && (
              <Row
                className="lt-storage-item"
                data-current
                label={<span className="lt-storage-pick">{t.storageNew}</span>}
              />
            )}
          </Group>
        </Section>
      )}
      <BackendForm
        // A different storage starts from its own saved values.
        key={selected ?? NEW_STORAGE_ID}
        t={t}
        settings={settings}
        backend={current ? withoutPassword(current) : EMPTY}
        hasPassword={current?.has_password ?? false}
        heading={showList ? (current ? storageName(t, current) : t.storageNew) : undefined}
        onSaved={(after, id) => {
          changed(after);
          setSelected(id);
        }}
        onRemoved={(after) => {
          changed(after);
          setSelected(after.default ?? after.backends[0]?.id ?? NEW_STORAGE_ID);
        }}
      />
      {!adding && (
        <div className="lt-storage-add">
          <button type="button" className="lt-link" onClick={() => setSelected(NEW_STORAGE_ID)}>
            <Plus className="h-3.5 w-3.5" aria-hidden />
            {t.storageAddAnother}
          </button>
        </div>
      )}
    </>
  );
}

/**
 * The form of one storage. Text is saved when a field loses focus or on Return, the type and
 * switches as soon as they change; a new storage is created once it has an address.
 */
function BackendForm({
  t,
  settings,
  backend,
  hasPassword,
  heading,
  onSaved,
  onRemoved,
}: {
  t: Dictionary;
  settings: StorageSettings;
  backend: StorageBackendConfig;
  hasPassword: boolean;
  heading?: string;
  onSaved: (after: StorageSettings, id: string) => void;
  onRemoved: (after: StorageSettings) => void;
}) {
  const [draft, setDraft] = useState<StorageBackendConfig>(backend);
  const [password, setPassword] = useState("");
  const [saveProblem, setSaveProblem] = useState<Problem | null>(null);
  const [result, setResult] = useState<Result | null>(null);

  const problems: {
    endpoint: UrlProblem | null;
    site: UrlProblem | null;
    proxy: UrlProblem | null;
  } = {
    endpoint: urlProblem(draft.endpoint_url),
    site: draft.kind === "openlist" ? urlProblem(draft.site_url ?? "") : null,
    proxy: urlProblem(draft.proxy_url ?? "", PROXY_SCHEMES),
  };
  const valid = problems.endpoint === null && problems.site === null && problems.proxy === null;

  // Saves run one after another, each with the newest text: a blur while an earlier save is
  // still out is queued, not dropped, and what the user typed meanwhile is never overwritten.
  const latestDraft = useLatest(draft);
  const latestPassword = useLatest(password);
  const latestSettings = useLatest(settings);
  const savedForm = useRef<StorageBackendConfig>(backend);
  const queue = useRef<Promise<void>>(Promise.resolve());
  const saveNow = async (override?: StorageBackendConfig) => {
    const base = override ?? latestDraft.current;
    const next = { ...base, id: savedForm.current.id };
    const typed = latestPassword.current;
    const before = latestSettings.current;
    const isNew = next.id === NEW_STORAGE_ID;
    const nothingNew = typed === "" && same(next, savedForm.current) && !isNew;
    // A new storage is only created once there is an address to keep.
    if (nothingNew || (isNew && next.endpoint_url.trim() === "")) return;
    // The first storage, or the one cloud drop already uses, stays the one it uses.
    const makeDefault = before.default === null || before.default === next.id;
    try {
      const after = await api.saveStorageBackend(cleaned(next), typed || null, makeDefault);
      // A new one is the backend that was not there before.
      const kept = isNew
        ? (after.backends.find((b) => !before.backends.some((o) => o.id === b.id)) ??
          after.backends[after.backends.length - 1])
        : after.backends.find((b) => b.id === next.id);
      if (!kept) return;
      const keptConfig = withoutPassword(kept);
      savedForm.current = keptConfig;
      setSaveProblem(null);
      // Only what was sent becomes the saved form; text typed since stays as it is.
      setDraft((d) => (same(d, next) ? keptConfig : { ...d, id: keptConfig.id }));
      setPassword((p) => (p === typed ? "" : p));
      onSaved(after, keptConfig.id);
    } catch (error) {
      setSaveProblem(toProblem(error));
    }
  };
  const enqueue = (override?: StorageBackendConfig) => {
    queue.current = queue.current.then(() => saveNow(override));
  };
  const commit = () => {
    if (valid) enqueue();
  };
  const textProps = {
    onBlur: commit,
    onKeyDown: (e: React.KeyboardEvent<HTMLInputElement>) => {
      if (e.key === "Enter" && !isImeEnter(e)) e.currentTarget.blur();
    },
  };

  const test = useAction(async () => {
    setResult({ text: t.storageTesting });
    try {
      const check = await api.testStorage(cleaned(draft), password || null);
      const text = check.public_links ? t.storageTestOkLinks : t.storageTestOkNoLinks;
      setResult({
        text: check.cleartext_http ? `${text} ${t.storageTestCleartext}` : text,
        tone: "ok",
      });
    } catch (error) {
      setResult({ problem: toProblem(error) });
    }
  });
  const remove = async () => {
    try {
      onRemoved(await api.deleteStorageBackend(savedForm.current.id));
    } catch (error) {
      setSaveProblem(toProblem(error));
    }
  };

  const urlMessage = (problem: UrlProblem | null, hint = t.urlNeedsScheme) =>
    problem === null ? null : problem === "scheme" ? hint : t.urlInvalid;
  const describe = (problem: string | null, usual?: React.ReactNode) =>
    problem ? <StatusText tone="danger">{problem}</StatusText> : usual;
  const stored = savedForm.current.id !== NEW_STORAGE_ID;
  const passwordNote = hasPassword
    ? t.storagePasswordSaved
    : stored && backend.username !== "" && backend.endpoint_url !== ""
      ? t.storagePasswordMissing
      : undefined;
  const keychainNote = settings.fallback_in_use
    ? t.storageFallbackNotice
    : secretPlace(t, settings.secret_backend, false);
  const set = (patch: Partial<StorageBackendConfig>) => setDraft({ ...draft, ...patch });

  return (
    <Section title={heading} note={heading ? undefined : t.settingsStorageDesc}>
      {saveProblem && (
        <p className="lt-note lt-note-lead">
          {t.storageSaveFailed} <ErrorText t={t} problem={saveProblem} />
        </p>
      )}
      <Group>
        <Row
          label={<label htmlFor="set-storage-kind">{t.storageKindLabel}</label>}
          description={draft.kind === "webdav" ? t.storageKindWebdavDesc : undefined}
        >
          <Select
            id="set-storage-kind"
            value={draft.kind}
            onChange={(e) => {
              const next = { ...draft, kind: e.target.value as StorageKind };
              setDraft(next);
              if (valid) enqueue(next);
            }}
          >
            <option value="openlist">{t.storageKindOpenlist}</option>
            <option value="webdav">{t.storageKindWebdav}</option>
          </Select>
        </Row>
        <Row
          label={<label htmlFor="set-storage-url">{t.storageUrlLabel}</label>}
          description={describe(urlMessage(problems.endpoint))}
        >
          <Field
            id="set-storage-url"
            width="lg"
            aria-invalid={problems.endpoint !== null || undefined}
            placeholder="https://pan.example.com/dav"
            value={draft.endpoint_url}
            onChange={(e) => set({ endpoint_url: e.target.value })}
            {...textProps}
          />
        </Row>
        <Row label={<label htmlFor="set-storage-user">{t.storageUsername}</label>}>
          <Field
            id="set-storage-user"
            width="md"
            autoComplete="off"
            value={draft.username}
            onChange={(e) => set({ username: e.target.value })}
            {...textProps}
          />
        </Row>
        <Row
          label={<label htmlFor="set-storage-password">{t.storagePassword}</label>}
          description={
            <>
              {passwordNote} {keychainNote}
            </>
          }
        >
          <Field
            id="set-storage-password"
            type="password"
            width="md"
            autoComplete="off"
            // Write-only: Rust never sends the stored password back, only that there is one;
            // an empty field keeps it.
            placeholder={hasPassword ? "••••••••" : undefined}
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            {...textProps}
          />
        </Row>
        <Row label={<label htmlFor="set-storage-dir">{t.storageBaseDirLabel}</label>}>
          <Field
            id="set-storage-dir"
            width="md"
            placeholder="lightning-drop"
            value={draft.base_dir}
            onChange={(e) => set({ base_dir: e.target.value })}
            {...textProps}
          />
        </Row>
        {draft.kind === "openlist" && (
          <Row
            label={<label htmlFor="set-storage-site">{t.storageSiteUrlLabel}</label>}
            description={describe(urlMessage(problems.site), t.storageSiteUrlDesc)}
          >
            <Field
              id="set-storage-site"
              width="md"
              aria-invalid={problems.site !== null || undefined}
              placeholder={t.optional}
              value={draft.site_url ?? ""}
              onChange={(e) => set({ site_url: e.target.value || null })}
              {...textProps}
            />
          </Row>
        )}
        <Row
          label={<label htmlFor="set-storage-label">{t.storageLabel}</label>}
          description={t.storageLabelDesc}
        >
          <Field
            id="set-storage-label"
            width="md"
            maxLength={64}
            placeholder={t.optional}
            value={draft.label}
            onChange={(e) => set({ label: e.target.value })}
            {...textProps}
          />
        </Row>
        <details className="lt-disclosure">
          <summary className="lt-row">
            <div className="lt-row-main">{t.storageAdvanced}</div>
          </summary>
          <Row
            indent
            label={<label htmlFor="set-storage-proxy">{t.storageProxy}</label>}
            description={describe(
              urlMessage(problems.proxy, t.proxyNeedsScheme),
              t.storageProxyDesc,
            )}
          >
            <Field
              id="set-storage-proxy"
              width="lg"
              aria-invalid={problems.proxy !== null || undefined}
              placeholder={t.optional}
              value={draft.proxy_url ?? ""}
              onChange={(e) => set({ proxy_url: e.target.value || null })}
              {...textProps}
            />
          </Row>
          <Row indent label={t.storageInsecure} description={t.storageInsecureDesc}>
            <Toggle
              label={t.storageInsecure}
              checked={draft.allow_insecure_http ?? false}
              onChange={(v) => {
                const next = { ...draft, allow_insecure_http: v || undefined };
                setDraft(next);
                if (valid) enqueue(next);
              }}
            />
          </Row>
        </details>
        <Row
          label={t.storageTestLabel}
          description={
            result &&
            ("problem" in result ? (
              <ErrorText t={t} problem={result.problem} />
            ) : (
              <StatusText tone={result.tone}>{result.text}</StatusText>
            ))
          }
        >
          <PushButton
            disabled={test.pending || !valid || draft.endpoint_url.trim() === ""}
            onClick={() => test.run()}
          >
            {t.storageTestBtn}
          </PushButton>
        </Row>
      </Group>
      {/* Destructive: its own last group, like the details on Devices & People. */}
      {stored && (
        <Group className="lt-group-after">
          <Row label={t.storageRemove} description={t.storageRemoveDesc}>
            <ConfirmButton
              danger
              label={t.peopleRemoveBtn}
              confirmLabel={t.storageRemoveConfirm}
              cancelLabel={t.cancel}
              onConfirm={remove}
            />
          </Row>
        </Group>
      )}
    </Section>
  );
}
