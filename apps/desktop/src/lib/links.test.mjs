// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  extractDeviceCode,
  extractInvite,
  extractPairingCode,
  extractShareLink,
  inspectTicket,
  pathsFromText,
} from "./links.ts";

// Tickets and the device code exactly as lightning-proto encodes them (its frozen fixtures
// `tests/fixtures/baseline/ticket_uris.json` and `device_code_uri.txt`).
const P2P =
  "lightning://v2/eyJraW5kIjoicDJwIiwic2hhcmVfaWQiOiIxMDAwMDAwMC0wMDAwLTQwMDAtODAwMC0wMDAwMDAwMDAwMDMiLCJibG9iX3RpY2tldCI6ImJsb2JhYWFhMTIzNCIsIm5hbWUiOiJyZXBvcnQucGRmIiwiaXNfZGlyIjpmYWxzZSwicmVxdWlyZXNfcGFzc3dvcmQiOnRydWV9";
const E2EE =
  "lightning://v2/eyJraW5kIjoib3Blbl9saXN0X2UyZWUiLCJzaGFyZV9pZCI6IjEwMDAwMDAwLTAwMDAtNDAwMC04MDAwLTAwMDAwMDAwMDAwNCIsInJlbW90ZV9wYXRoIjoibGlnaHRuaW5nLWRyb3AvYWJjL3Bob3Rvcy56aXAubGlnaHRuaW5nLWUyZWUiLCJrZXlfYjY0IjoiYTJWNWEyVjVhMlY1YTJWNWEyVjVhMlY1YTJWNWEyVjVhMlY1YTJWNWEyVSIsImZpbGVfbmFtZSI6InBob3Rvcy56aXAiLCJpc196aXAiOnRydWUsInRvdGFsX2J5dGVzIjo5ODc2NTQzMjF9";
const DIRECT =
  "lightning://v2/eyJraW5kIjoib3Blbl9saXN0X2RpcmVjdCIsInNoYXJlX2lkIjoiMTAwMDAwMDAtMDAwMC00MDAwLTgwMDAtMDAwMDAwMDAwMDBiIiwiZG93bmxvYWRfdXJsIjoiaHR0cHM6Ly9hbGlzdC5leGFtcGxlLmNvbS9kL2xpZ2h0bmluZy1kcm9wL2FiYy9hLnR4dD9zaWduPXh5eiIsImZpbGVfbmFtZSI6ImEudHh0IiwidG90YWxfYnl0ZXMiOjEyfQ";
const DEVICE =
  "lightning://device/v1/eyJub2RlX2lkIjoiN2YzYTljMWQ1ZTJiNGE2ZjgwOTFhMmIzYzRkNWU2ZjcwODE5MmEzYjRjNWQ2ZTdmODA5MWEyYjNjNGQ1ZTZmNyIsIm5hbWUiOiJNYWNCb29rIFBybyIsInBsYXRmb3JtIjoibWFjX29zIn0";

const encode = (ticket) =>
  "lightning://v2/" + Buffer.from(JSON.stringify(ticket), "utf8").toString("base64url");

test("a share link is found inside the text it was pasted with", () => {
  assert.equal(extractShareLink(P2P), P2P);
  assert.equal(extractShareLink(`  ${P2P}\n`), P2P);
  assert.equal(extractShareLink(`Here is the file: ${P2P}`), P2P);
  assert.equal(extractShareLink(`给你：${P2P}。收到说一声`), P2P);
  assert.equal(extractShareLink(`"${P2P}", thanks`), P2P);
  assert.equal(extractShareLink(`<${P2P}>`), P2P);
});

test("text without a share link yields nothing", () => {
  assert.equal(extractShareLink(""), null);
  assert.equal(extractShareLink("lightning://v2/"), null);
  assert.equal(extractShareLink("https://example.com/v2/abc"), null);
  // A device code is not a share link, and the other way round.
  assert.equal(extractShareLink(DEVICE), null);
  assert.equal(extractDeviceCode(P2P), null);
});

test("a device code is found inside the text it was pasted with", () => {
  assert.equal(extractDeviceCode(DEVICE), DEVICE);
  assert.equal(extractDeviceCode(`my code: ${DEVICE} (paste it in Devices)`), DEVICE);
  // The prefix has a version: an unversioned one is not a code this app can read.
  assert.equal(extractDeviceCode("lightning://device/abc"), null);
});

test("a P2P ticket says its name and whether it needs a password", () => {
  assert.deepEqual(inspectTicket(P2P), {
    kind: "p2p",
    name: "report.pdf",
    folder: false,
    totalBytes: null,
    requiresPassword: true,
  });
});

test("OpenList tickets say their name and size", () => {
  assert.deepEqual(inspectTicket(E2EE), {
    kind: "open_list_e2ee",
    name: "photos.zip",
    folder: false,
    totalBytes: 987654321,
    requiresPassword: false,
  });
  assert.deepEqual(inspectTicket(DIRECT), {
    kind: "open_list_direct",
    name: "a.txt",
    folder: false,
    totalBytes: 12,
    requiresPassword: false,
  });
});

test("cloud tickets of this version read like the old ones", () => {
  const encrypted = encode({
    kind: "cloud",
    share_id: "x",
    file_name: "a.txt",
    total_bytes: 3,
    source: { via: "own_backend", backend_fp: "f", remote_path: "x.lenc" },
    key_b64: "k",
  });
  assert.equal(inspectTicket(encrypted)?.kind, "open_list_e2ee");
  assert.equal(inspectTicket(encrypted)?.totalBytes, 3);
  const plain = encode({ kind: "cloud", share_id: "x", file_name: "a.txt", source: { via: "link", parts: ["u"] } });
  assert.equal(inspectTicket(plain)?.kind, "open_list_direct");
});

test("names in a ticket are read as UTF-8", () => {
  const link = encode({ kind: "p2p", share_id: "x", blob_ticket: "b", name: "季度报告 📊", is_dir: true });
  assert.equal(inspectTicket(link)?.name, "季度报告 📊");
  assert.equal(inspectTicket(link)?.folder, true);
});

test("the descriptive fields of a ticket are optional", () => {
  // Only what a download cannot do without is required in the ticket; the rest has defaults.
  assert.deepEqual(inspectTicket(encode({ kind: "p2p", share_id: "x", blob_ticket: "b" })), {
    kind: "p2p",
    name: "",
    folder: false,
    totalBytes: null,
    requiresPassword: false,
  });
});

test("a link that cannot be read has no preview", () => {
  assert.equal(inspectTicket("lightning://v2/!!!"), null);
  assert.equal(inspectTicket("lightning://v2/bm90IGpzb24"), null);
  assert.equal(inspectTicket(encode({ kind: "from_the_future" })), null);
  assert.equal(inspectTicket(encode("just a string")), null);
  assert.equal(inspectTicket(DEVICE), null);
  assert.equal(inspectTicket(""), null);
});

test("pasted paths: one absolute path per line, quotes removed, the rest ignored", () => {
  assert.deepEqual(pathsFromText("/Users/me/a.txt\n/Users/me/My Folder\n"), [
    "/Users/me/a.txt",
    "/Users/me/My Folder",
  ]);
  assert.deepEqual(pathsFromText('"C:\\Users\\me\\a b.txt"\r\n"D:\\x"'), [
    "C:\\Users\\me\\a b.txt",
    "D:\\x",
  ]);
  assert.deepEqual(pathsFromText("\\\\nas\\share\\file.zip"), ["\\\\nas\\share\\file.zip"]);
  assert.deepEqual(pathsFromText("/a\n/a"), ["/a"]);
  assert.deepEqual(pathsFromText("hello world"), []);
  assert.deepEqual(pathsFromText("relative/path.txt"), []);
  assert.deepEqual(pathsFromText(P2P), []);
  assert.deepEqual(pathsFromText("https://example.com/a"), []);
});

/** A v3 link as `CompactShareTicket::encode_uri` writes it: lowercase RFC 4648 base32. */
function compact(flags, relay = "euc1-1") {
  const relayBytes = Buffer.from(relay, "utf8");
  const bytes = Buffer.concat([
    Buffer.from([1, flags | 0b0100]),
    Buffer.alloc(16, 7),
    Buffer.alloc(32, 9),
    Buffer.alloc(32, 11),
    Buffer.from([relayBytes.length]),
    relayBytes,
  ]);
  const alphabet = "abcdefghijklmnopqrstuvwxyz234567";
  let out = "";
  let buffer = 0;
  let bits = 0;
  for (const byte of bytes) {
    buffer = ((buffer << 8) | byte) & 0xffff;
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      out += alphabet[(buffer >> bits) & 31];
    }
  }
  if (bits > 0) out += alphabet[(buffer << (5 - bits)) & 31];
  return "lightning://v3/" + out;
}

test("a compact (v3) link is a share link too, in any case", () => {
  const link = compact(0b10);
  assert.equal(extractShareLink(`here: ${link}.`), link);
  assert.equal(extractShareLink(link.toUpperCase()), link.toUpperCase());
  assert.deepEqual(inspectTicket(link), {
    kind: "p2p",
    name: "",
    folder: false,
    totalBytes: null,
    requiresPassword: true,
  });
  assert.equal(inspectTicket(compact(0b01)).folder, true);
  // A newer format is not previewed (the core says what it is).
  assert.equal(inspectTicket("lightning://v3/aeaa"), null);
});

test("a v3 cloud link (format 2) is previewed from the ticket in it", () => {
  // The link `lightning-proto` writes and keeps decoding (tests/cloud_link_format.rs).
  const link = readFileSync(
    new URL("../../../../crates/lightning-proto/tests/fixtures/cloud/v3_e2ee_link.txt", import.meta.url),
    "utf8",
  ).trim();
  assert.equal(extractShareLink(`here: ${link}.`), link);
  assert.deepEqual(inspectTicket(link), {
    kind: "open_list_e2ee",
    name: "photos.zip",
    folder: false,
    totalBytes: 3 * 2 ** 30,
    requiresPassword: false,
  });
  // Cut short: no preview (the core says the link is damaged).
  assert.equal(inspectTicket(link.slice(0, -40)), null);
});

test("an invite is found in text, and is what the pairing field takes before a device code", () => {
  const invite = "lightning://invite/v1/eyJub2RlX2lkIjoiYWJjIn0";
  assert.equal(extractInvite(`join me: ${invite} (10 min)`), invite);
  assert.equal(extractShareLink(invite), null);
  assert.equal(extractDeviceCode(invite), null);
  assert.equal(extractPairingCode(`${DEVICE} ${invite}`), invite);
  assert.equal(extractPairingCode(DEVICE), DEVICE);
  assert.equal(extractPairingCode(P2P), null);
});
