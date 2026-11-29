// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import {
  defaultShortcuts,
  hasProblems,
  rebaseDraft,
  sameConfig,
  settingsProblems,
  settingsToSave,
} from "./settings.ts";
import { DEFAULT_LINK_OPTIONS, shareRequest } from "./share-request.ts";

const saved = () => ({
  device_id: "id",
  device_name: "MacBook",
  locale: "auto",
  onboarding_completed: true,
  theme: "system",
  native_vibrancy: true,
  autostart: false,
  download_dir: "/Users/me/Downloads/Lightning",
  shortcuts: { clipboard_popup: "Cmd+Shift+V", quick_send: "Cmd+Shift+L" },
  bridge: { enabled: true, port: 53318, enable_mdns: true, enable_tls: true, allow_insecure_http_bearer: false },
  network: { custom_relay_url: "https://relay.example.com" },
  openlist: {
    endpoint_url: "https://pan.example.com/dav",
    username: "me",
    password: " secret ",
    base_dir: "lightning-drop",
    public_base_url: null,
    proxy_url: null,
  },
  telemetry: { enabled: false, install_id: "x", endpoint_url: null },
  updater: { auto_check_and_download: true, custom_endpoint_url: null, mirror_prefix: null, proxy_url: null },
  clipboard: { enabled: true, sync_with_trusted_devices: true, sync_via_openlist: false, max_history: 100 },
});

test("a config as saved has no problems and saves as itself", () => {
  const config = saved();
  assert.equal(hasProblems(settingsProblems(config)), false);
  assert.ok(sameConfig(settingsToSave(config, config), config));
});

test("a relay address that would not parse is never saved; the stored one stays", () => {
  const draft = saved();
  draft.network.custom_relay_url = "relay.example.com";
  draft.native_vibrancy = false;
  assert.equal(settingsProblems(draft).relayUrl, "scheme");
  const sending = settingsToSave(draft, saved());
  assert.equal(sending.network.custom_relay_url, "https://relay.example.com");
  // The valid change made at the same time still goes through.
  assert.equal(sending.native_vibrancy, false);
});

test("text is trimmed on the way out; an emptied optional field becomes null", () => {
  const draft = saved();
  draft.device_name = "  Studio   Mac ";
  draft.network.custom_relay_url = "   ";
  draft.openlist.endpoint_url = " https://dav.example.com/dav ";
  draft.openlist.username = " me ";
  draft.updater.proxy_url = " socks5://127.0.0.1:1080 ";
  const sending = settingsToSave(draft, saved());
  assert.equal(sending.device_name, "Studio Mac");
  assert.equal(sending.network.custom_relay_url, null);
  assert.equal(sending.openlist.endpoint_url, "https://dav.example.com/dav");
  assert.equal(sending.openlist.username, "me");
  assert.equal(sending.updater.proxy_url, "socks5://127.0.0.1:1080");
  // A password may begin or end with a space.
  assert.equal(sending.openlist.password, " secret ");
});

test("an empty device name is not saved", () => {
  const draft = saved();
  draft.device_name = "   ";
  assert.equal(settingsProblems(draft).deviceName, "empty");
  assert.equal(settingsToSave(draft, saved()).device_name, "MacBook");
});

test("each URL field is checked on its own", () => {
  const draft = saved();
  draft.openlist.endpoint_url = "pan.example.com/dav";
  draft.openlist.public_base_url = "not a url";
  draft.updater.mirror_prefix = "ghproxy.com";
  draft.updater.proxy_url = "ftp://proxy";
  assert.deepEqual(settingsProblems(draft), {
    deviceName: null,
    relayUrl: null,
    openlistUrl: "scheme",
    openlistSiteUrl: "invalid",
    updaterMirror: "scheme",
    updaterProxy: "invalid",
  });
  const sending = settingsToSave(draft, saved());
  assert.equal(sending.openlist.endpoint_url, "https://pan.example.com/dav");
  assert.equal(sending.openlist.public_base_url, null);
  assert.equal(sending.updater.mirror_prefix, null);
  assert.equal(sending.updater.proxy_url, null);
});

test("the whole config is always sent: nothing is dropped on the way", () => {
  // A field left out of `update_config` silently takes its default in Rust (a new device id).
  const config = saved();
  assert.deepEqual(Object.keys(settingsToSave(config, config)).sort(), Object.keys(config).sort());
  assert.equal(settingsToSave(config, config).device_id, "id");
  assert.equal(settingsToSave(config, config).telemetry.install_id, "x");
});

test("default shortcuts follow the platform, like the core's", () => {
  assert.deepEqual(defaultShortcuts("macos"), { clipboard_popup: "Cmd+Shift+V", quick_send: "Cmd+Shift+L" });
  assert.deepEqual(defaultShortcuts("windows"), { clipboard_popup: "Ctrl+Shift+V", quick_send: "Ctrl+Shift+L" });
  assert.deepEqual(defaultShortcuts("linux"), { clipboard_popup: "Ctrl+Shift+V", quick_send: "Ctrl+Shift+L" });
});

const options = (patch = {}) => ({ ...DEFAULT_LINK_OPTIONS, ...patch });

test("a peer-to-peer link sends its limits as whole numbers", () => {
  assert.deepEqual(shareRequest(["/a"], options({ password: " pw ", maxDownloads: "5" })), {
    paths: ["/a"],
    mode: "p2p_seeding",
    password: "pw",
    ttl_hours: 24,
    max_downloads: 5,
    burn_after_read: false,
  });
});

test("a download limit of 0 or blank is sent as no limit", () => {
  assert.equal(shareRequest(["/a"], options({ maxDownloads: "0" })).max_downloads, undefined);
  assert.equal(shareRequest(["/a"], options({ maxDownloads: "" })).max_downloads, undefined);
});

test("a download limit that is not a whole number blocks the request", () => {
  assert.equal(shareRequest(["/a"], options({ maxDownloads: "1.5" })), null);
  assert.equal(shareRequest(["/a"], options({ maxDownloads: "-3" })), null);
  // …unless burn-after-read is on, which replaces the limit and disables the field.
  const burn = shareRequest(["/a"], options({ maxDownloads: "1.5", burnAfterRead: true }));
  assert.equal(burn.burn_after_read, true);
  assert.equal(burn.max_downloads, undefined);
});

test("an OpenList link carries only what OpenList can honour", () => {
  const request = shareRequest(
    ["/a"],
    options({ mode: "open_list_archive", password: "pw", maxDownloads: "3", burnAfterRead: true, ttlHours: "" }),
  );
  assert.deepEqual(request, {
    paths: ["/a"],
    mode: "open_list_archive",
    encryption: "e2ee",
    ttl_hours: undefined,
    burn_after_read: false,
  });
});

test("nothing selected, nothing to request", () => {
  assert.equal(shareRequest([], options()), null);
});

test("a saved config that changes under a draft keeps only the text being typed", () => {
  const before = saved();
  const draft = { ...saved(), device_name: "Studio", openlist: { ...saved().openlist, password: "new" } };
  const after = { ...saved(), theme: "dark", openlist: { ...saved().openlist, username: "other" } };
  const next = rebaseDraft(draft, before, after);
  assert.equal(next.device_name, "Studio", "typed and not saved");
  assert.equal(next.theme, "dark", "saved elsewhere");
  assert.equal(next.openlist.username, "other", "untouched text follows the saved value");
  assert.equal(next.openlist.password, "new");
  assert.equal(sameConfig(rebaseDraft(before, before, after), after), true);
});
