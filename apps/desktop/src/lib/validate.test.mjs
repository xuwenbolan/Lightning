// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import {
  cleanDeviceName,
  comboProblem,
  DEVICE_NAME_MAX,
  parseDownloadLimit,
  PROXY_SCHEMES,
  sameCombo,
  urlProblem,
  HTTPS_ONLY,
} from "./validate.ts";

test("download limit: blank and 0 mean unlimited", () => {
  assert.deepEqual(parseDownloadLimit(""), { ok: true, value: undefined });
  assert.deepEqual(parseDownloadLimit("   "), { ok: true, value: undefined });
  // 0 must never reach the core: a limit of 0 makes a link nobody can open.
  assert.deepEqual(parseDownloadLimit("0"), { ok: true, value: undefined });
  assert.deepEqual(parseDownloadLimit("000"), { ok: true, value: undefined });
});

test("download limit: whole numbers within u32", () => {
  assert.deepEqual(parseDownloadLimit("1"), { ok: true, value: 1 });
  assert.deepEqual(parseDownloadLimit(" 25 "), { ok: true, value: 25 });
  assert.deepEqual(parseDownloadLimit("4294967295"), { ok: true, value: 4294967295 });
  assert.deepEqual(parseDownloadLimit("4294967296"), { ok: false });
});

test("download limit: decimals, signs and words are refused", () => {
  for (const text of ["1.5", "-3", "+2", "1e3", "ten", "3 4", "٣"]) {
    assert.deepEqual(parseDownloadLimit(text), { ok: false }, text);
  }
});

test("an optional URL field may be blank", () => {
  assert.equal(urlProblem(""), null);
  assert.equal(urlProblem("   "), null);
});

test("http(s) URLs with a host are accepted", () => {
  for (const url of [
    "https://relay.example.com",
    "http://10.0.0.2:3340/",
    "https://pan.example.com/dav",
    "  https://relay.example.com  ",
    "HTTPS://Relay.Example.com",
  ]) {
    assert.equal(urlProblem(url), null, url);
  }
});

test("the inputs that used to stop the app from starting are refused", () => {
  // No scheme: the usual slip, and the user is told what to add.
  assert.equal(urlProblem("relay.example.com"), "scheme");
  assert.equal(urlProblem("relay.example.com/path"), "scheme");
  // Parses as a URL whose scheme is the host name.
  assert.equal(urlProblem("relay.example.com:443"), "scheme");
  assert.equal(urlProblem("not a url"), "invalid");
  assert.equal(urlProblem("https://relay example.com"), "invalid");
  assert.equal(urlProblem("ftp://relay.example.com"), "invalid");
  assert.equal(urlProblem("https://"), "invalid");
  assert.equal(urlProblem("file:///etc/passwd"), "invalid");
});

test("the update mirror must be https: plain http is a prefix to fix", () => {
  assert.equal(urlProblem("https://ghproxy.example.com/", HTTPS_ONLY), null);
  assert.equal(urlProblem("http://ghproxy.example.com/", HTTPS_ONLY), "scheme");
  assert.equal(urlProblem("ghproxy.example.com", HTTPS_ONLY), "scheme");
  assert.equal(urlProblem("ftp://ghproxy.example.com", HTTPS_ONLY), "invalid");
});

test("the proxy field also takes SOCKS5", () => {
  assert.equal(urlProblem("socks5://127.0.0.1:1080", PROXY_SCHEMES), null);
  assert.equal(urlProblem("socks5h://proxy.local:1080", PROXY_SCHEMES), null);
  assert.equal(urlProblem("http://127.0.0.1:7890", PROXY_SCHEMES), null);
  assert.equal(urlProblem("127.0.0.1:7890", PROXY_SCHEMES), "scheme");
  assert.equal(urlProblem("socks5://127.0.0.1:1080"), "invalid");
});

test("device name: trimmed, single-spaced, capped; blank is no name", () => {
  assert.equal(cleanDeviceName("  My   Mac  "), "My Mac");
  assert.equal(cleanDeviceName(""), null);
  assert.equal(cleanDeviceName("   "), null);
  assert.equal([...cleanDeviceName("名".repeat(200))].length, DEVICE_NAME_MAX);
  // Counted in characters, not UTF-16 units: an emoji is not cut in half.
  assert.equal(cleanDeviceName("😀".repeat(100)), "😀".repeat(DEVICE_NAME_MAX));
});

test("a global shortcut needs Ctrl, Alt or Cmd; Shift alone would swallow typing", () => {
  assert.equal(comboProblem("Shift+V", ""), "modifier");
  assert.equal(comboProblem("V", ""), "modifier");
  assert.equal(comboProblem("Shift+Digit1", ""), "modifier");
  assert.equal(comboProblem("Ctrl+V", ""), null);
  assert.equal(comboProblem("Alt+Shift+V", ""), null);
  assert.equal(comboProblem("Cmd+Shift+V", ""), null);
  assert.equal(comboProblem("Super+V", ""), null);
});

test("a function key may stand alone", () => {
  assert.equal(comboProblem("F5", ""), null);
  assert.equal(comboProblem("Shift+F12", ""), null);
  assert.equal(comboProblem("F", ""), "modifier");
});

test("the two shortcuts must differ, whatever the order of the modifiers", () => {
  assert.equal(comboProblem("Cmd+Shift+V", "Cmd+Shift+V"), "duplicate");
  assert.equal(comboProblem("Shift+Cmd+V", "Cmd+Shift+V"), "duplicate");
  assert.equal(comboProblem("Cmd+Shift+V", "Cmd+Shift+L"), null);
  // The other shortcut being off is not a clash.
  assert.equal(comboProblem("Cmd+Shift+V", ""), null);
  assert.equal(sameCombo("ctrl+shift+v", "Shift+Ctrl+V"), true);
});
