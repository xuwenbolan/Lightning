// One way to turn a failure into words, and the one place that says what can be done about it
// (`errorAction`). Commands reject with `{ code, message }`
// (`lightning_core::AppError`) or, from a shell that has not switched yet, with a plain string;
// transfers carry `error_code` + `error`. All of them become a `Problem`, and `problemText` is
// the only place that maps a code to what the user reads. `message` is English and may name
// node ids or paths, so it is never the headline: it is what the details disclosure shows.
import type { Dictionary } from "./i18n/index.ts";

/** Mirrors `lightning_core::ErrorCode` (snake_case), in the order of `error_codes!` in error.rs. */
export const ERROR_CODES = [
  "invalid_ticket",
  "unsupported_ticket",
  "invalid_device_code",
  "own_device_code",
  "invalid_invite",
  "invite_expired",
  "old_device_code",
  "share_not_found",
  "share_expired",
  "share_revoked",
  "download_limit_reached",
  "password_required",
  "wrong_password",
  "too_many_attempts",
  "peer_unreachable",
  "peer_refused",
  "unsupported",
  "timeout",
  "cancelled",
  "interrupted",
  "transfer_running",
  "share_active",
  "share_cleanup_pending",
  "device_not_found",
  "device_not_trusted",
  "contact_not_found",
  "not_allowed",
  "offer_not_found",
  "offer_mismatch",
  "too_large",
  "device_kind_mismatch",
  "bridge_disabled",
  "bridge_port_unavailable",
  "bridge_unavailable",
  "bridge_tls_required",
  "openlist_not_configured",
  "openlist_auth_failed",
  "openlist_unreachable",
  "openlist_error",
  "decrypt_failed",
  "archive_rejected",
  "unsafe_link",
  "link_expired",
  "link_needs_account",
  "no_space",
  "secret_store_unavailable",
  "file_not_found",
  "permission_denied",
  "invalid_input",
  "invalid_config",
  "already_running",
  "identity_damaged",
  "proxy_unreachable",
  "proxy_refused",
  "proxy_cleartext_refused",
  "network_unreachable",
  "proxy_blocked",
  "internal",
] as const;

export type ErrorCode = (typeof ERROR_CODES)[number];

/** Mirrors `lightning_core::AppError` as a command rejects with it. */
export interface AppError {
  code: ErrorCode;
  message: string;
  /** The input it is about: a dotted settings key or a share policy field. Left out when none. */
  field?: string;
}

/** A failure, ready to be shown: what kind it is, and the raw text for the details. */
export interface Problem {
  code: ErrorCode;
  /** Raw English text from the core or the platform; empty when there is none. */
  detail: string;
}

const KNOWN = new Set<string>(ERROR_CODES);

/** A code this version has words for; anything else (a newer core, a typo) is `internal`. */
export function toErrorCode(code: unknown): ErrorCode {
  return typeof code === "string" && KNOWN.has(code) ? (code as ErrorCode) : "internal";
}

/** Whatever a promise rejected with, as a `Problem`. */
export function toProblem(error: unknown): Problem {
  if (typeof error === "string") return { code: "internal", detail: error };
  if (error instanceof Error) return { code: "internal", detail: error.message };
  if (typeof error === "object" && error !== null) {
    const { code, message } = error as Record<string, unknown>;
    if (typeof code === "string" || typeof message === "string") {
      return { code: toErrorCode(code), detail: typeof message === "string" ? message : "" };
    }
  }
  return { code: "internal", detail: error == null ? "" : String(error) };
}

/** A problem the frontend found itself, before asking the core. */
export function localProblem(code: ErrorCode): Problem {
  return { code, detail: "" };
}

/**
 * Why a transfer's or share's file could not be revealed or opened. Rust refuses only when the
 * record has no file or the file is no longer where it was (moved or deleted); a shell that
 * sends a specific code is believed, a bare string reads as "moved or deleted".
 */
export function fileGoneError(error: unknown): AppError {
  const problem = toProblem(error);
  return {
    code: problem.code === "internal" ? "file_not_found" : problem.code,
    message: problem.detail,
  };
}

/** The failure of a finished transfer (`TransferProgressEvent.error_code` / `.error`). */
export function transferProblem(transfer: {
  error?: string | null;
  error_code?: string | null;
}): Problem {
  return { code: toErrorCode(transfer.error_code), detail: transfer.error ?? "" };
}

const TEXT: Record<ErrorCode, (t: Dictionary) => string> = {
  invalid_ticket: (t) => t.errInvalidTicket,
  unsupported_ticket: (t) => t.errUnsupportedTicket,
  invalid_device_code: (t) => t.errInvalidDeviceCode,
  own_device_code: (t) => t.errOwnDeviceCode,
  invalid_invite: (t) => t.errInvalidInvite,
  invite_expired: (t) => t.errInviteExpired,
  old_device_code: (t) => t.errOldDeviceCode,
  share_not_found: (t) => t.errShareNotFound,
  share_expired: (t) => t.errShareExpired,
  share_revoked: (t) => t.errShareRevoked,
  download_limit_reached: (t) => t.errDownloadLimitReached,
  password_required: (t) => t.errPasswordRequired,
  wrong_password: (t) => t.errWrongPassword,
  too_many_attempts: (t) => t.errTooManyAttempts,
  peer_unreachable: (t) => t.errPeerUnreachable,
  peer_refused: (t) => t.errPeerRefused,
  unsupported: (t) => t.errUnsupported,
  timeout: (t) => t.errTimeout,
  cancelled: (t) => t.errCancelled,
  interrupted: (t) => t.errInterrupted,
  transfer_running: (t) => t.errTransferRunning,
  share_active: (t) => t.errShareActive,
  share_cleanup_pending: (t) => t.errShareCleanupPending,
  device_not_found: (t) => t.errDeviceNotFound,
  device_not_trusted: (t) => t.errDeviceNotTrusted,
  contact_not_found: (t) => t.errContactNotFound,
  not_allowed: (t) => t.errNotAllowed,
  offer_not_found: (t) => t.errOfferNotFound,
  offer_mismatch: (t) => t.errOfferMismatch,
  too_large: (t) => t.errTooLarge,
  device_kind_mismatch: (t) => t.errDeviceKindMismatch,
  bridge_disabled: (t) => t.errBridgeDisabled,
  bridge_port_unavailable: (t) => t.errBridgePortUnavailable,
  bridge_unavailable: (t) => t.errBridgeUnavailable,
  bridge_tls_required: (t) => t.errBridgeTlsRequired,
  openlist_not_configured: (t) => t.errStorageNotConfigured,
  openlist_auth_failed: (t) => t.errStorageAuthFailed,
  openlist_unreachable: (t) => t.errStorageUnreachable,
  openlist_error: (t) => t.errStorageError,
  decrypt_failed: (t) => t.errDecryptFailed,
  archive_rejected: (t) => t.errArchiveRejected,
  unsafe_link: (t) => t.errUnsafeLink,
  link_expired: (t) => t.errLinkExpired,
  link_needs_account: (t) => t.errLinkNeedsAccount,
  no_space: (t) => t.errNoSpace,
  secret_store_unavailable: (t) => t.errSecretStoreUnavailable,
  file_not_found: (t) => t.errFileNotFound,
  permission_denied: (t) => t.errPermissionDenied,
  invalid_input: (t) => t.errInvalidInput,
  invalid_config: (t) => t.errInvalidConfig,
  already_running: (t) => t.errAlreadyRunning,
  identity_damaged: (t) => t.errIdentityDamaged,
  proxy_unreachable: (t) => t.errProxyUnreachable,
  proxy_refused: (t) => t.errProxyRefused,
  proxy_cleartext_refused: (t) => t.errProxyCleartextRefused,
  network_unreachable: (t) => t.errNetworkUnreachable,
  proxy_blocked: (t) => t.errProxyBlocked,
  internal: (t) => t.errInternal,
};

/**
 * The codes whose sentence names the other side: the `…Named` message (with `{name}`) when
 * the caller knows who it is, the generic one ("the other device") otherwise.
 */
const NAMED: Partial<Record<ErrorCode, (t: Dictionary) => string>> = {
  peer_unreachable: (t) => t.errPeerUnreachableNamed,
  peer_refused: (t) => t.errPeerRefusedNamed,
  unsupported: (t) => t.errUnsupportedNamed,
  device_not_trusted: (t) => t.errDeviceNotTrustedNamed,
  not_allowed: (t) => t.errNotAllowedNamed,
  offer_mismatch: (t) => t.errOfferMismatchNamed,
};

/**
 * What the user reads for a problem, in the language of `t`. `peer` is the name of the
 * device or person on the other side, when the context has one.
 */
export function problemText(t: Dictionary, problem: Problem, peer?: string | null): string {
  const named = peer ? NAMED[problem.code] : undefined;
  if (named) return named(t).replace("{name}", () => peer as string);
  return TEXT[problem.code](t);
}

/** Where in Settings an action leads. Mapped to the page's categories by the caller. */
export type SettingsTarget = "storage" | "files" | "network" | "phone" | "updates";

/**
 * What the UI offers next to a failure (design-w2 5.6). Every failure also has its raw text
 * behind Details (`ErrorText`), so "Details" is not an action here. An action is offered only
 * where it works: `retry` needs a way to try the same thing again (5.3), `copy_link_instead`
 * a send to someone, `change_folder` a receive.
 */
export type ErrorAction =
  | { kind: "retry" }
  | { kind: "check_updates" }
  | { kind: "open_settings"; target: SettingsTarget }
  | { kind: "change_folder" }
  | { kind: "add_device" }
  | { kind: "copy_link_instead" }
  | { kind: "show_request" }
  | { kind: "focus_password" };

const RETRY: ErrorAction = { kind: "retry" };
const settings = (target: SettingsTarget): ErrorAction => ({ kind: "open_settings", target });

const ACTIONS: Partial<Record<ErrorCode, ErrorAction>> = {
  unsupported_ticket: { kind: "check_updates" },
  password_required: { kind: "focus_password" },
  wrong_password: { kind: "focus_password" },
  peer_unreachable: RETRY,
  timeout: RETRY,
  interrupted: RETRY,
  device_not_trusted: { kind: "add_device" },
  not_allowed: { kind: "copy_link_instead" },
  too_large: { kind: "show_request" },
  openlist_not_configured: settings("storage"),
  openlist_auth_failed: settings("storage"),
  openlist_unreachable: RETRY,
  no_space: { kind: "change_folder" },
  permission_denied: { kind: "change_folder" },
  invalid_config: settings("files"),
  bridge_disabled: settings("phone"),
  bridge_port_unavailable: settings("phone"),
  bridge_tls_required: settings("phone"),
  proxy_unreachable: settings("network"),
  proxy_refused: settings("network"),
  proxy_blocked: settings("network"),
  proxy_cleartext_refused: settings("storage"),
  network_unreachable: RETRY,
};

/** The action for a failure with `code`, or null when the text is all there is. */
export function errorAction(code: ErrorCode): ErrorAction | null {
  return ACTIONS[code] ?? null;
}

/**
 * Failures that are not the product going wrong: shown in the neutral colour, without the
 * red mark (the user stopped it, or Lightning quit while it ran).
 */
export function isNeutralFailure(code: ErrorCode): boolean {
  return code === "cancelled" || code === "interrupted";
}

/**
 * Whether the raw text is shown without being asked for. For a failure without a code the
 * generic sentence says nothing, so the raw text is all the user has to go on.
 */
export function showsDetailByDefault(problem: Problem): boolean {
  return problem.code === "internal" && problem.detail !== "";
}
