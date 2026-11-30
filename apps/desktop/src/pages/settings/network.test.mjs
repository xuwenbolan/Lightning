// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { dictionaries } from "../../lib/i18n/index.ts";
import {
  isSocks,
  passwordInClear,
  proxyAddressProblem,
  settingsProblems,
  settingsToSave,
  usernameProblem,
} from "../../lib/settings.ts";
import { fieldFor, fieldOf } from "./fields.ts";
import {
  directRules,
  orderedRows,
  statusLines,
  testAnnouncement,
  testRowText,
  tunCapturesLan,
} from "./network-copy.ts";
import { storageName } from "./storage-names.ts";

const zh = dictionaries["zh-CN"];
const en = dictionaries["en-US"];

const status = (proxy = {}, tun = {}, extra = {}) => ({
  proxy: {
    mode: "auto",
    effective: "direct",
    display: null,
    source: null,
    kind: null,
    pac_detected: false,
    reason: "no_proxy",
    error_code: null,
    ...proxy,
  },
  relay: { route: "direct", reason: "no_proxy", display: null },
  p2p_direct: true,
  restart_required: false,
  tun: { detected: false, interface: null, fake_ip: false, lan_bypassed: null, ...tun },
  ...extra,
});

test("the status line says how requests leave, with the proxy's address and where it came from", () => {
  assert.deepEqual(statusLines(en, status()), [{ tone: "ok", text: "Connecting directly. No proxy in use." }]);
  assert.deepEqual(
    statusLines(en, status({ effective: "system", display: "127.0.0.1:7890", source: "macos" })),
    [{ tone: "ok", text: "Using the system proxy 127.0.0.1:7890 (macOS Network settings)" }],
  );
  assert.equal(
    statusLines(zh, status({ effective: "system", display: "127.0.0.1:7890", source: "windows" }))[0].text,
    "正在使用系统代理 127.0.0.1:7890（Windows 代理设置）",
  );
  assert.equal(statusLines(en, status({ effective: "pac" }))[0].text, en.netPac);
  assert.equal(
    statusLines(en, status({ mode: "manual", effective: "manual", display: "proxy.lan:3128" }))[0].text,
    "Using proxy.lan:3128",
  );
});

test("a proxy that cannot be reached is the first line, in danger", () => {
  const [line] = statusLines(
    en,
    status({ effective: "system", display: "127.0.0.1:7890", error_code: "proxy_unreachable" }),
  );
  assert.deepEqual(line, { tone: "danger", text: "Can't reach the proxy 127.0.0.1:7890." });
});

test("TUN, a PAC this system cannot use and a pending restart each get a neutral line", () => {
  const lines = statusLines(
    en,
    status({ pac_detected: true }, { detected: true, interface: "utun4" }, { restart_required: true }),
  );
  assert.deepEqual(
    lines.map((l) => l.tone),
    ["ok", "off", "off", "off"],
  );
  assert.match(lines[2].text, /utun4/);
  assert.equal(tunCapturesLan(status({}, { detected: true, lan_bypassed: false })), true);
  assert.equal(tunCapturesLan(status({}, { detected: true, lan_bypassed: null })), false);
});

test("the rules for proxy apps name the process as the platform names it", () => {
  assert.equal(directRules("macos")[0].line, "PROCESS-NAME,Lightning,DIRECT");
  assert.equal(directRules("windows")[0].line, "PROCESS-NAME,Lightning.exe,DIRECT");
  assert.ok(directRules("windows").every((r) => r.line.includes("Lightning.exe")));
});

test("test results: relay, storage, updates, route and time, or why it failed", () => {
  const rows = [
    { target: "updater", ok: true, route: "proxy", reason: "system", latency_ms: 210, error_code: null },
    { target: "relay", ok: true, route: "proxy", reason: "system", latency_ms: 142, error_code: null },
    { target: "openlist", ok: false, route: "direct", reason: "local", latency_ms: null, error_code: "network_unreachable" },
  ];
  assert.deepEqual(orderedRows(rows).map((r) => r.target), ["relay", "openlist", "updater"]);
  assert.deepEqual(testRowText(en, rows[1]), { tone: "ok", text: "Proxy · 142 ms" });
  assert.deepEqual(testRowText(zh, rows[1]), { tone: "ok", text: "代理 · 142 毫秒" });
  const failed = testRowText(en, rows[2]);
  assert.equal(failed.tone, "danger");
  assert.match(failed.text, /^Failed: /);
  // A code this version does not know still reads as a failure.
  assert.match(testRowText(en, { ...rows[2], error_code: "something_new" }).text, /^Failed: /);
  assert.equal(
    testAnnouncement(en, rows),
    "Relay: proxy, 142 milliseconds. Cloud Storage: failed. Updates: proxy, 210 milliseconds.",
  );
});

test("the manual proxy address: http, https or SOCKS, a host, and never a password", () => {
  for (const ok of ["", "http://127.0.0.1:7890", "https://proxy.example.com", "socks5h://10.0.0.2:1080", "socks5://h:1", "http://alice@proxy:3128"]) {
    assert.equal(proxyAddressProblem(ok), null, ok);
  }
  for (const bad of ["127.0.0.1:7890", "ftp://h", "http://", "http://a b"]) {
    assert.equal(proxyAddressProblem(bad), "scheme", bad);
  }
  assert.equal(proxyAddressProblem("http://alice:s3cret@proxy:3128"), "password");
  assert.equal(isSocks("SOCKS5H://h:1"), true);
  assert.equal(isSocks("http://h:1"), false);
  assert.equal(usernameProblem("al:ice"), true);
  assert.equal(usernameProblem("alice"), false);
});

test("a password travels in clear unless the proxy is https or on this computer", () => {
  assert.equal(passwordInClear("http://proxy.example.com:3128"), true);
  assert.equal(passwordInClear("socks5h://10.0.0.2:1080"), true);
  assert.equal(passwordInClear("https://proxy.example.com"), false);
  assert.equal(passwordInClear("http://127.0.0.1:7890"), false);
  assert.equal(passwordInClear("http://localhost:7890"), false);
  assert.equal(passwordInClear(""), false);
});

const config = () => ({
  device_id: "id",
  device_name: "Mac",
  network: {
    custom_relay_url: null,
    proxy: { mode: "auto", manual_url: "", username: "", relay: "auto", p2p_direct: true, no_proxy: [], probe: true, cache_ttl_secs: 21600, rules: [] },
    relays: [],
  },
  updater: { mirror_prefix: null, proxy_url: null },
});

test("Manual is not saved before it has an address; a bad address keeps the saved one", () => {
  const saved = config();
  const draft = config();
  draft.network.proxy.mode = "manual";
  assert.equal(settingsProblems(draft).proxyUrl, "required");
  assert.equal(settingsToSave(draft, saved).network.proxy.mode, "auto", "waits for the address");

  draft.network.proxy.manual_url = " http://127.0.0.1:7890 ";
  const sending = settingsToSave(draft, saved);
  assert.equal(sending.network.proxy.mode, "manual");
  assert.equal(sending.network.proxy.manual_url, "http://127.0.0.1:7890");

  draft.network.proxy.manual_url = "http://a:pw@h:1";
  assert.equal(settingsProblems(draft).proxyUrl, "password");
  assert.equal(settingsToSave(draft, saved).network.proxy.manual_url, "", "never sent with a password");
});

test("a blank name is left out, as Rust leaves it out; a name is trimmed", () => {
  const draft = { ...config(), display_name: "   " };
  assert.equal("display_name" in settingsToSave(draft, config()), false);
  draft.display_name = "  Anna  Li ";
  assert.equal(settingsToSave(draft, config()).display_name, "Anna Li");
});

test("a refusal names its field, and the field is found on the page", () => {
  assert.equal(fieldOf({ code: "invalid_config", message: "x", field: "network.proxy.manual_url" }), "network.proxy.manual_url");
  assert.equal(fieldOf({ code: "internal", message: "x" }), null);
  assert.equal(fieldOf("text"), null);
  assert.deepEqual(fieldFor("network.proxy.manual_url"), { category: "network", id: "set-proxy-url" });
  assert.equal(fieldFor("no.such.key"), null);
  assert.equal(fieldFor(null), null);
});

test("a storage without a name is called by its account", () => {
  const backend = { id: "x", kind: "openlist", label: "", endpoint_url: "https://pan.example.com/dav", username: "me", base_dir: "d" };
  assert.equal(storageName(en, backend), "me@pan.example.com");
  assert.equal(storageName(en, { ...backend, label: " Home " }), "Home");
  assert.equal(storageName(en, { ...backend, username: "" }), "pan.example.com");
  assert.equal(storageName(en, { ...backend, endpoint_url: "" }), en.storageNew);
});
