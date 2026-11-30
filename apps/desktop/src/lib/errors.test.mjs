// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import {
  ERROR_CODES,
  errorAction,
  fileGoneError,
  isNeutralFailure,
  localProblem,
  problemText,
  showsDetailByDefault,
  toErrorCode,
  toProblem,
  transferProblem,
} from "./errors.ts";
import { dictionaries } from "./i18n/index.ts";

test("a rejection with a code keeps the code and its message as the detail", () => {
  assert.deepEqual(toProblem({ code: "wrong_password", message: "invalid password" }), {
    code: "wrong_password",
    detail: "invalid password",
  });
});

test("a plain string rejection (a shell without error codes) is an uncoded problem", () => {
  assert.deepEqual(toProblem("share authorization rejected: invalid password"), {
    code: "internal",
    detail: "share authorization rejected: invalid password",
  });
});

test("a code from a newer core falls back to the generic problem, detail kept", () => {
  assert.deepEqual(toProblem({ code: "quota_exceeded", message: "over quota" }), {
    code: "internal",
    detail: "over quota",
  });
  assert.equal(toErrorCode("quota_exceeded"), "internal");
  assert.equal(toErrorCode(undefined), "internal");
  // Names inherited from Object are not codes.
  assert.equal(toErrorCode("toString"), "internal");
});

test("anything else a promise can reject with still becomes a problem", () => {
  assert.deepEqual(toProblem(new TypeError("boom")), { code: "internal", detail: "boom" });
  assert.deepEqual(toProblem(undefined), { code: "internal", detail: "" });
  assert.deepEqual(toProblem(null), { code: "internal", detail: "" });
  assert.deepEqual(toProblem(42), { code: "internal", detail: "42" });
  assert.deepEqual(toProblem({ message: "no code" }), { code: "internal", detail: "no code" });
});

test("a failed transfer carries its code and its English text", () => {
  assert.deepEqual(transferProblem({ error: "peer gone", error_code: "peer_unreachable" }), {
    code: "peer_unreachable",
    detail: "peer gone",
  });
  // Rows written before error codes existed have only the text.
  assert.deepEqual(transferProblem({ error: "old row", error_code: null }), {
    code: "internal",
    detail: "old row",
  });
  assert.deepEqual(transferProblem({}), { code: "internal", detail: "" });
});

test("every code has its own sentence in both languages", () => {
  for (const locale of ["zh-CN", "en-US"]) {
    const t = dictionaries[locale];
    const seen = new Map();
    for (const code of ERROR_CODES) {
      const text = problemText(t, localProblem(code));
      assert.ok(text.length > 0, `${locale} ${code}`);
      assert.equal(seen.get(text), undefined, `${locale}: ${code} reads like ${seen.get(text)}`);
      seen.set(text, code);
    }
  }
});

test("the user never reads the raw message as the headline", () => {
  const t = dictionaries["en-US"];
  const raw = "control auth failed: node k51qzi5uqu5dh9x refused";
  assert.equal(problemText(t, toProblem(raw)), t.errInternal);
  assert.equal(problemText(t, toProblem({ code: "peer_refused", message: raw })), t.errPeerRefused);
});

test("the raw text is open by default only when there is no code to explain the failure", () => {
  assert.equal(showsDetailByDefault(toProblem("raw text")), true);
  assert.equal(showsDetailByDefault(toProblem({ code: "internal", message: "" })), false);
  assert.equal(showsDetailByDefault(toProblem({ code: "timeout", message: "30s" })), false);
});

test("the code list has no duplicates and ends with the fallback", () => {
  assert.equal(new Set(ERROR_CODES).size, ERROR_CODES.length);
  assert.equal(ERROR_CODES.at(-1), "internal");
});

test("a refused reveal reads as moved or deleted unless the shell names the reason", () => {
  assert.deepEqual(fileGoneError("this transfer has no file on this computer"), {
    code: "file_not_found",
    message: "this transfer has no file on this computer",
  });
  assert.deepEqual(fileGoneError({ code: "permission_denied", message: "EACCES" }), {
    code: "permission_denied",
    message: "EACCES",
  });
});

test("the codes are exactly the core's, in its order", async () => {
  const { readFileSync } = await import("node:fs");
  const source = readFileSync(
    new URL("../../../../crates/lightning-core/src/error.rs", import.meta.url),
    "utf8",
  );
  const start = source.indexOf("\nerror_codes! {");
  const block = source.slice(start, source.indexOf("\n}\n", start));
  const core = [...block.matchAll(/=> "(\w+)",/g)].map((m) => m[1]);
  assert.ok(core.length > 40, "the core's list was not read");
  assert.deepEqual([...ERROR_CODES], core);
});

test("the sentences about the other side name them when the caller knows who", () => {
  const en = dictionaries["en-US"];
  const zh = dictionaries["zh-CN"];
  const p = (code) => localProblem(code);
  assert.equal(
    problemText(en, p("peer_unreachable"), "Anna"),
    "Can't reach Anna. Make sure it's on and Lightning is open, then try again.",
  );
  assert.equal(problemText(zh, p("peer_refused"), "Anna"), "Anna 拒绝了这个请求。");
  // Without a name, the generic wording; a name never changes a sentence that has none.
  assert.equal(problemText(en, p("peer_unreachable")), en.errPeerUnreachable);
  assert.equal(problemText(en, p("peer_unreachable"), ""), en.errPeerUnreachable);
  assert.equal(problemText(en, p("timeout"), "Anna"), en.errTimeout);
  // A name is inserted literally.
  assert.equal(problemText(en, p("peer_refused"), "$& $1"), "$& $1 declined.");
  for (const t of [en, zh]) {
    for (const code of ERROR_CODES) {
      const text = problemText(t, p(code), "Anna");
      assert.ok(!/\{\w+\}/.test(text), `${code}: a placeholder left in "${text}"`);
    }
  }
});

test("every action names something the UI can do, and retry only where trying again helps", () => {
  const kinds = new Set([
    "retry",
    "check_updates",
    "open_settings",
    "change_folder",
    "add_device",
    "copy_link_instead",
    "show_request",
    "focus_password",
  ]);
  for (const code of ERROR_CODES) {
    const action = errorAction(code);
    if (action) assert.ok(kinds.has(action.kind), `${code}: ${action.kind}`);
  }
  const retried = ERROR_CODES.filter((code) => errorAction(code)?.kind === "retry");
  assert.deepEqual(retried.sort(), [
    "interrupted",
    "network_unreachable",
    "openlist_unreachable",
    "peer_unreachable",
    "timeout",
  ]);
  assert.deepEqual(errorAction("no_space"), { kind: "change_folder" });
  assert.deepEqual(errorAction("openlist_auth_failed"), { kind: "open_settings", target: "storage" });
  assert.deepEqual(errorAction("proxy_unreachable"), { kind: "open_settings", target: "network" });
  assert.deepEqual(errorAction("unsupported_ticket"), { kind: "check_updates" });
  assert.equal(errorAction("transfer_running"), null);
  assert.equal(errorAction("internal"), null);
});

test("cancelled and interrupted are not shown as failures of the product", () => {
  assert.deepEqual(
    ERROR_CODES.filter(isNeutralFailure),
    ["cancelled", "interrupted"],
  );
});
