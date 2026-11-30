import { useEffect, useState } from "react";
import { X } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import {
  Field,
  Group,
  IconButton,
  PushButton,
  Row,
  Section,
  Select,
  StatusText,
  Toggle,
} from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { toProblem, type Problem } from "@/lib/errors";
import { useAction, useTauriEvent } from "@/lib/hooks";
import { fmt, type Dictionary } from "@/lib/i18n";
import { isSocks, passwordInClear } from "@/lib/settings";
import {
  api,
  type AppConfig,
  type CongestionControl,
  type ConnectionTest,
  type ProxyCredentials,
  type ProxyMode,
  type QuicWindows,
  type RelayTokenState,
  type SecretBackend,
} from "@/lib/tauri";
import { isImeEnter } from "@/lib/utils";
import { urlProblem } from "@/lib/validate";
import { modeDescription, modeLabel, PROXY_MODES, testAnnouncement } from "./network-copy";
import { ConnectionTestRow, NetworkStatusRows, type StatusState } from "./NetworkStatus";
import type { SectionContext } from "./shared";

/** At most this many entries in `network.relays` (the core refuses more). */
const MAX_RELAYS = 16;
/** How long "Checking network…" may show before the page says the status is not available. */
const STATUS_WAIT_MS = 3000;

/** Where a password or token is kept, in words. */
export function secretPlace(
  t: Dictionary,
  store: SecretBackend | undefined,
  fallback: boolean,
): string {
  if (fallback || store === "file") return t.secretInFile;
  return store === "credential_manager" ? t.secretInCredentialManager : t.secretInKeychain;
}

/**
 * Settings > Network: the proxy (mode, live status, test, manual proxy with a write-only
 * password), finding devices on the local network, relays (with write-only tokens), the proxy
 * for updates, and the speed options, which are advanced and collapsed.
 */
export function NetworkSection({
  t,
  draft,
  saved,
  problems,
  apply,
  edit,
  textProps,
  describe,
  urlMessage,
  fieldError,
  platform,
}: SectionContext & { saved: AppConfig; platform: string }) {
  const proxy = draft.network.proxy;
  const savedProxy = saved.network.proxy;

  // ---- Live status ----
  const [status, setStatus] = useState<StatusState>({ kind: "loading" });
  useEffect(() => {
    let live = true;
    const slow = setTimeout(() => {
      if (live) setStatus((s) => (s.kind === "loading" ? { kind: "unavailable" } : s));
    }, STATUS_WAIT_MS);
    api.networkStatus().then(
      (next) => live && setStatus({ kind: "ready", status: next }),
      () => live && setStatus((s) => (s.kind === "ready" ? s : { kind: "unavailable" })),
    );
    return () => {
      live = false;
      clearTimeout(slow);
    };
  }, []);
  useTauriEvent(api.onCoreEvent, (ev) => {
    if (ev.event === "network_status") setStatus({ kind: "ready", status: ev.status });
  });

  // ---- Connection test ----
  const [test, setTest] = useState<ConnectionTest | null>(null);
  const [testProblem, setTestProblem] = useState<Problem | null>(null);
  const runTest = useAction(async () => {
    setTestProblem(null);
    try {
      const result = await api.testNetwork();
      setTest(result);
      setStatus({ kind: "ready", status: result.status });
      announce(testAnnouncement(t, result.rows));
    } catch (error) {
      setTest(null);
      setTestProblem(toProblem(error));
    }
  });

  // ---- Manual proxy credentials (the password never comes back, only whether one is saved) ----
  const [creds, setCreds] = useState<ProxyCredentials | null>(null);
  const [password, setPassword] = useState("");
  const [passwordProblem, setPasswordProblem] = useState<Problem | null>(null);
  const credsKey = `${savedProxy.mode}|${savedProxy.manual_url}|${savedProxy.username}`;
  useEffect(() => {
    let live = true;
    api.proxyCredentials().then(
      (next) => live && setCreds(next),
      () => live && setCreds(null),
    );
    return () => {
      live = false;
    };
  }, [credsKey]);
  const savePassword = useAction(async (next: string | null) => {
    setPasswordProblem(null);
    try {
      setCreds(await api.setProxyPassword(next ?? ""));
      setPassword("");
      announce(t.addNameSaved);
    } catch (error) {
      setPasswordProblem(toProblem(error));
    }
  });
  // The core keys the password by the saved address and needs a user name for it.
  const canSetPassword =
    savedProxy.manual_url.trim() !== "" && (creds?.username ?? "") !== "" && proxy.mode === "manual";
  const passwordSaved = creds?.password_saved ?? false;
  const clearText =
    (passwordSaved || password !== "") &&
    ((creds?.password_in_clear ?? false) || passwordInClear(proxy.manual_url));

  // ---- Relay tokens ----
  const [tokens, setTokens] = useState<RelayTokenState[]>([]);
  const relaysKey = saved.network.relays.map((r) => r.url).join("\n");
  useEffect(() => {
    let live = true;
    api.listRelayTokens().then(
      (next) => live && setTokens(next),
      () => live && setTokens([]),
    );
    return () => {
      live = false;
    };
  }, [relaysKey]);
  const [tokenProblem, setTokenProblem] = useState<{ url: string; problem: Problem } | null>(null);
  const saveToken = useAction(async (url: string, token: string) => {
    setTokenProblem(null);
    try {
      setTokens(await api.setRelayToken(url, token));
    } catch (error) {
      setTokenProblem({ url, problem: toProblem(error) });
    }
  });

  // ---- Adding a relay ----
  const [newRelay, setNewRelay] = useState("");
  const [relayAddProblem, setRelayAddProblem] = useState<string | null>(null);
  const relays = draft.network.relays;
  const addRelay = () => {
    const url = newRelay.trim();
    if (url === "") return;
    const problem = urlProblem(url);
    if (problem) {
      setRelayAddProblem(problem === "scheme" ? t.urlNeedsScheme : t.urlInvalid);
      return;
    }
    if (relays.some((r) => r.url.trim() === url)) {
      setRelayAddProblem(t.relayDuplicate);
      return;
    }
    if (relays.length >= MAX_RELAYS) {
      setRelayAddProblem(t.relayListFull);
      return;
    }
    setRelayAddProblem(null);
    setNewRelay("");
    void apply((c) => ({ ...c, network: { ...c.network, relays: [...c.network.relays, { url }] } }));
  };

  const proxyUrlMessage =
    problems.proxyUrl === "scheme"
      ? t.proxyAddressInvalid
      : problems.proxyUrl === "password"
        ? t.proxyAddressPassword
        : null;

  return (
    <>
      <Section title={t.netProxyTitle}>
        <Group>
          <Row
            label={<label htmlFor="set-proxy-mode">{t.proxyMode}</label>}
            description={modeDescription(t, proxy.mode)}
          >
            <Select
              id="set-proxy-mode"
              value={proxy.mode}
              onChange={(e) => {
                const mode = e.target.value as ProxyMode;
                // Manual without an address is kept on screen until one is typed (the core
                // refuses a manual proxy with no address).
                if (mode === "manual" && proxy.manual_url.trim() === "") {
                  edit((c) => ({
                    ...c,
                    network: { ...c.network, proxy: { ...c.network.proxy, mode } },
                  }));
                } else {
                  void apply((c) => ({
                    ...c,
                    network: { ...c.network, proxy: { ...c.network.proxy, mode } },
                  }));
                }
              }}
            >
              {PROXY_MODES.map((mode) => (
                <option key={mode} value={mode}>
                  {modeLabel(t, mode)}
                </option>
              ))}
            </Select>
          </Row>
          {proxy.mode === "manual" && (
            <>
              <Row
                indent
                label={<label htmlFor="set-proxy-url">{t.proxyAddress}</label>}
                description={
                  fieldError("network.proxy.manual_url") ??
                  fieldError("network.proxy.relay") ??
                  describe(proxyUrlMessage, isSocks(proxy.manual_url) ? t.proxySocksNote : undefined)
                }
              >
                <Field
                  id="set-proxy-url"
                  width="lg"
                  aria-invalid={proxyUrlMessage !== null || undefined}
                  placeholder="http://127.0.0.1:7890"
                  value={proxy.manual_url}
                  onChange={(e) =>
                    edit((c) => ({
                      ...c,
                      network: {
                        ...c.network,
                        proxy: { ...c.network.proxy, manual_url: e.target.value },
                      },
                    }))
                  }
                  {...textProps}
                />
              </Row>
              <Row
                indent
                label={<label htmlFor="set-proxy-user">{t.proxyUsername}</label>}
                description={
                  fieldError("network.proxy.username") ??
                  describe(problems.proxyUser && t.proxyUsernameInvalid)
                }
              >
                <Field
                  id="set-proxy-user"
                  width="md"
                  autoComplete="off"
                  aria-invalid={problems.proxyUser !== null || undefined}
                  value={proxy.username}
                  onChange={(e) =>
                    edit((c) => ({
                      ...c,
                      network: {
                        ...c.network,
                        proxy: { ...c.network.proxy, username: e.target.value },
                      },
                    }))
                  }
                  {...textProps}
                />
              </Row>
              <Row
                indent
                label={<label htmlFor="set-proxy-password">{t.proxyPassword}</label>}
                description={
                  <>
                    {passwordProblem ? (
                      <ErrorText t={t} problem={passwordProblem} />
                    ) : canSetPassword ? (
                      secretPlace(t, creds?.store, creds?.fallback_in_use ?? false)
                    ) : (
                      t.proxyPasswordNeedsUser
                    )}
                    {passwordSaved && (
                      <>
                        {" "}
                        <button
                          type="button"
                          className="lt-link lt-link-inline"
                          disabled={savePassword.pending}
                          onClick={() => savePassword.run(null)}
                        >
                          {t.proxyPasswordRemove}
                        </button>
                      </>
                    )}
                    {clearText && (
                      <>
                        <span className="lt-net-warn">
                          <StatusText tone="danger" live={false}>
                            {t.proxyCleartext}
                          </StatusText>
                        </span>
                      </>
                    )}
                  </>
                }
              >
                <Field
                  id="set-proxy-password"
                  type="password"
                  width="md"
                  autoComplete="off"
                  disabled={!canSetPassword}
                  // Write-only: an empty field keeps the saved password.
                  placeholder={passwordSaved ? t.proxyPasswordSaved : undefined}
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  onBlur={() => {
                    if (password !== "") void savePassword.run(password);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && !isImeEnter(e)) e.currentTarget.blur();
                  }}
                />
              </Row>
            </>
          )}
          <Row label={t.netStatusLabel} description={<NetworkStatusRows t={t} state={status} platform={platform} />} />
          <ConnectionTestRow
            t={t}
            running={runTest.pending}
            result={test}
            problem={testProblem}
            onRun={() => void runTest.run()}
          />
        </Group>
      </Section>

      <Section title={t.netLanTitle}>
        <Group>
          <Row label={t.lanDiscovery} description={t.lanDiscoveryDesc}>
            <Toggle
              label={t.lanDiscovery}
              checked={draft.network.lan_discovery}
              onChange={(v) =>
                apply((c) => ({ ...c, network: { ...c.network, lan_discovery: v } }))
              }
            />
          </Row>
        </Group>
      </Section>

      <Section title={t.netRelayTitle} note={t.restartToApply}>
        <Group>
          <Row
            label={<label htmlFor="set-relay-url">{t.relayUrl}</label>}
            description={
              fieldError("network.custom_relay_url") ??
              describe(urlMessage(problems.relayUrl, t.urlNeedsScheme), t.relayUrlDesc)
            }
          >
            <Field
              id="set-relay-url"
              width="lg"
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

      <Section
        title={t.moreRelays}
        note={(saved.network.custom_relay_url ?? "") !== "" ? t.moreRelaysIgnored : t.moreRelaysDesc}
      >
        <Group>
          {relays.map((relay) => (
            <RelayRow
              key={relay.url}
              t={t}
              url={relay.url}
              tokenSaved={tokens.find((s) => s.url === relay.url)?.token_saved ?? false}
              stored={saved.network.relays.some((r) => r.url === relay.url)}
              busy={saveToken.pending}
              problem={tokenProblem?.url === relay.url ? tokenProblem.problem : null}
              onToken={(token) => void saveToken.run(relay.url, token)}
              onRemove={() =>
                void apply((c) => ({
                  ...c,
                  network: {
                    ...c.network,
                    relays: c.network.relays.filter((r) => r.url !== relay.url),
                  },
                }))
              }
            />
          ))}
          <Row
            label={<label htmlFor="set-relay-add">{t.relayAddLabel}</label>}
            description={
              fieldError("network.relays") ??
              (relayAddProblem ? <StatusText tone="danger">{relayAddProblem}</StatusText> : undefined)
            }
          >
            <Field
              id="set-relay-add"
              width="lg"
              placeholder="https://relay.example.com"
              aria-invalid={relayAddProblem !== null || undefined}
              value={newRelay}
              disabled={relays.length >= MAX_RELAYS}
              onChange={(e) => {
                setNewRelay(e.target.value);
                setRelayAddProblem(null);
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !isImeEnter(e)) addRelay();
              }}
            />
            <PushButton disabled={newRelay.trim() === "" || relays.length >= MAX_RELAYS} onClick={addRelay}>
              {t.relayAdd}
            </PushButton>
          </Row>
          {relays.length > 0 && (
            <Row label={t.defaultRelays} description={t.defaultRelaysDesc}>
              <Toggle
                label={t.defaultRelays}
                checked={draft.network.default_relays}
                onChange={(v) =>
                  apply((c) => ({ ...c, network: { ...c.network, default_relays: v } }))
                }
              />
            </Row>
          )}
        </Group>
      </Section>

      <Section>
        <Group>
          <details className="lt-disclosure">
            <summary className="lt-row">
              <div className="lt-row-main">{t.perServiceProxy}</div>
            </summary>
            <Row
              indent
              label={<label htmlFor="set-updater-proxy">{t.updaterProxyLabel}</label>}
              description={
                fieldError("updater.proxy_url") ??
                describe(urlMessage(problems.updaterProxy, t.proxyNeedsScheme), t.updaterProxyDesc)
              }
            >
              <Field
                id="set-updater-proxy"
                width="lg"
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
            <Row indent label={t.netTargetStorage} description={t.perServiceStorageNote} />
          </details>
          <details className="lt-disclosure">
            <summary className="lt-row">
              <div className="lt-row-main">{t.speedTitle}</div>
            </summary>
            <Row
              indent
              label={<label htmlFor="set-quic">{t.quicWindows}</label>}
              description={t.quicWindowsDesc}
            >
              <Select
                id="set-quic"
                value={draft.network.quic_windows}
                onChange={(e) =>
                  apply((c) => ({
                    ...c,
                    network: { ...c.network, quic_windows: e.target.value as QuicWindows },
                  }))
                }
              >
                <option value="long_range">{t.quicLongRange}</option>
                <option value="standard">{t.quicStandard}</option>
              </Select>
            </Row>
            <Row
              indent
              label={<label htmlFor="set-congestion">{t.congestion}</label>}
              description={t.congestionDesc}
            >
              <Select
                id="set-congestion"
                value={draft.network.congestion_control}
                onChange={(e) =>
                  apply((c) => ({
                    ...c,
                    network: {
                      ...c.network,
                      congestion_control: e.target.value as CongestionControl,
                    },
                  }))
                }
              >
                <option value="cubic">{t.congestionCubic}</option>
                <option value="bbr3">{t.congestionBbr}</option>
              </Select>
            </Row>
            <Row
              indent
              label={<label htmlFor="set-parallel">{t.parallelStreams}</label>}
              description={fieldError("network.parallel_streams") ?? t.parallelStreamsDesc}
            >
              <Select
                id="set-parallel"
                value={String(draft.network.parallel_streams)}
                onChange={(e) =>
                  apply((c) => ({
                    ...c,
                    network: { ...c.network, parallel_streams: Number(e.target.value) },
                  }))
                }
              >
                {Array.from({ length: 16 }, (_, i) => i + 1).map((n) => (
                  <option key={n} value={n}>
                    {fmt(t.parallelStreamsValue, { n })}
                  </option>
                ))}
              </Select>
            </Row>
          </details>
        </Group>
      </Section>
    </>
  );
}

/**
 * One relay of `network.relays`: its address, whether a token is saved (never the token), a
 * write-only field for a new one, and Remove.
 */
function RelayRow({
  t,
  url,
  tokenSaved,
  stored,
  busy,
  problem,
  onToken,
  onRemove,
}: {
  t: Dictionary;
  url: string;
  tokenSaved: boolean;
  /** Saved in the config already: the core keeps tokens only for relays in the saved list. */
  stored: boolean;
  busy: boolean;
  problem: Problem | null;
  onToken: (token: string) => void;
  onRemove: () => void;
}) {
  const [token, setToken] = useState("");
  return (
    <Row
      label={
        <span className="lt-mono lt-truncate" title={url}>
          {url}
        </span>
      }
      description={
        problem ? (
          <ErrorText t={t} problem={problem} />
        ) : tokenSaved ? (
          <>
            {t.relayTokenSaved}{" "}
            <button
              type="button"
              className="lt-link lt-link-inline"
              disabled={busy}
              onClick={() => onToken("")}
            >
              {t.relayTokenRemove}
            </button>
          </>
        ) : (
          t.relayTokenNone
        )
      }
    >
      <Field
        type="password"
        width="sm"
        autoComplete="off"
        aria-label={fmt(t.relayToken, { url })}
        placeholder={tokenSaved ? t.proxyPasswordSaved : t.relayTokenPlaceholder}
        disabled={!stored || busy}
        value={token}
        onChange={(e) => setToken(e.target.value)}
        onBlur={() => {
          if (token === "") return;
          onToken(token);
          setToken("");
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !isImeEnter(e)) e.currentTarget.blur();
        }}
      />
      <IconButton
        aria-label={fmt(t.relayRemove, { url })}
        title={t.relayRemoveShort}
        onClick={onRemove}
      >
        <X className="h-3.5 w-3.5" aria-hidden />
      </IconButton>
    </Row>
  );
}
