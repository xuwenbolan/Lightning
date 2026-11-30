//! Machine-readable error codes for everything a user can run into.
//!
//! Functions in this crate keep returning `anyhow::Result`. What this module adds is a code
//! that travels with the error to whoever shows it: the desktop shell turns an error into
//! `{ code, message }` with [`AppError::from`], and the frontend maps `code` to localized text.
//! `message` stays English and is for logs and as a last-resort fallback, never for matching.
//!
//! A code gets onto an error in one of two ways:
//! - explicitly, at the place that knows what went wrong: `AppError::new(code, "...")` as the
//!   error itself, or [`ResultExt::with_code`] on an existing result;
//! - implicitly, for the typed errors of the lower crates (`StorageError`, `NetError`,
//!   `TicketError`, `std::io::Error`), which [`ErrorCode::of`] classifies wherever they sit
//!   in the chain. A plain `?` on those already yields the right code.
//!
//! Codes are coarse on purpose and carry no user data, so they are also safe for logs.

use lightning_crypto::CipherError;
use lightning_net::{ContentRejected, ControlError, NetError, NetStage};
use lightning_proto::{refusal, TicketError};
use lightning_storage::StorageError;
use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! error_codes {
    ($( $(#[$attr:meta])* $variant:ident => $code:literal, )*) => {
        /// Why an operation failed. Serialized as the snake_case string given here; the list
        /// is mirrored by the frontend, so a code is never renamed once it has shipped.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum ErrorCode {
            $( $(#[$attr])* #[serde(rename = $code)] $variant, )*
        }

        impl ErrorCode {
            pub const ALL: &'static [ErrorCode] = &[ $( ErrorCode::$variant, )* ];

            pub fn as_str(self) -> &'static str {
                match self {
                    $( ErrorCode::$variant => $code, )*
                }
            }
        }
    };
}

error_codes! {
    // --- Links and codes the user pasted ---
    /// Not a Lightning share link, or a damaged one.
    InvalidTicket => "invalid_ticket",
    /// A valid link that this app does not download itself (a plain OpenList link opens in a
    /// browser), or a kind of link from a newer version.
    UnsupportedTicket => "unsupported_ticket",
    /// Not a device code, or a damaged one.
    InvalidDeviceCode => "invalid_device_code",
    /// The pasted invite (or device code) is this device's own.
    OwnDeviceCode => "own_device_code",
    /// Not an invite, or a damaged one.
    InvalidInvite => "invalid_invite",
    /// The invite is no longer valid: it was used, it expired, it was cancelled, the device
    /// that made it restarted, or too many wrong attempts were made on it. A new one is needed.
    InviteExpired => "invite_expired",
    /// A device code from an older version of Lightning. Those are not accepted any more:
    /// the other device has to create an invite.
    OldDeviceCode => "old_device_code",

    // --- What the sender of a share answered ---
    /// The sender does not have this share (any more), or the archive is gone from OpenList.
    ShareNotFound => "share_not_found",
    ShareExpired => "share_expired",
    /// The sender stopped sharing. 0.1.0 senders also report a used-up or expired share this way.
    ShareRevoked => "share_revoked",
    DownloadLimitReached => "download_limit_reached",
    /// The share has a password and none was given.
    PasswordRequired => "password_required",
    WrongPassword => "wrong_password",
    /// Too many wrong passwords for this share lately: the sender is not looking at further
    /// attempts for a while, not even right ones.
    TooManyAttempts => "too_many_attempts",

    // --- Reaching the other device ---
    /// No connection to the other device: offline, asleep, or no route.
    PeerUnreachable => "peer_unreachable",
    /// The other device answered and said no.
    PeerRefused => "peer_refused",
    /// The other device does not know this kind of request: it runs another version.
    Unsupported => "unsupported",
    Timeout => "timeout",
    /// Stopped by the user.
    Cancelled => "cancelled",
    /// The app quit, crashed or dropped the work while it was running.
    Interrupted => "interrupted",
    /// The transfer is still running: cancel it before removing its record.
    TransferRunning => "transfer_running",
    /// The share is still being shared, or someone it counted may still download it: it has
    /// to end before its record can be removed.
    ShareActive => "share_active",
    /// The share's cloud storage copy is still being deleted; its record stays until that is done.
    ShareCleanupPending => "share_cleanup_pending",

    // --- Trusted devices ---
    DeviceNotFound => "device_not_found",
    /// The other device has not added this one as a trusted device.
    DeviceNotTrusted => "device_not_trusted",

    // --- People ---
    ContactNotFound => "contact_not_found",

    // --- Direct sends ---
    /// The other device does not take files from this one: not one of its devices or
    /// People, or it turned requests off.
    NotAllowed => "not_allowed",
    /// The send or request does not exist (any more), or is past the point of this action.
    OfferNotFound => "offer_not_found",
    /// The files are not what the sender's offer said: nothing was saved.
    OfferMismatch => "offer_mismatch",
    /// Larger than this device takes without asking; it became a request instead.
    TooLarge => "too_large",

    // --- Phones and the LAN bridge ---
    /// The action does not fit this kind of device: a phone has no direct P2P channel, a
    /// desktop has no phone queue.
    DeviceKindMismatch => "device_kind_mismatch",
    /// The LAN service phones connect to is switched off in the settings.
    BridgeDisabled => "bridge_disabled",
    /// The LAN service cannot listen on its port: another program holds it, or the system
    /// reserves it.
    BridgePortUnavailable => "bridge_port_unavailable",
    /// The LAN service could not start for another reason.
    BridgeUnavailable => "bridge_unavailable",
    /// Pairing a phone by QR needs HTTPS for the LAN service (or plain HTTP with bearer
    /// tokens explicitly allowed): the phone's page could not sign in otherwise.
    BridgeTlsRequired => "bridge_tls_required",

    // --- OpenList ---
    StorageNotConfigured => "openlist_not_configured",
    StorageAuthFailed => "openlist_auth_failed",
    /// The OpenList server could not be reached.
    StorageUnreachable => "openlist_unreachable",
    /// The OpenList server answered with an error.
    StorageServerError => "openlist_error",
    /// Wrong key, or the encrypted archive is damaged or incomplete.
    DecryptFailed => "decrypt_failed",
    /// A received archive was refused: damaged, with entry paths that leave the download
    /// folder, or unpacking to far more data than its size allows.
    ArchiveRejected => "archive_rejected",
    /// The download address inside a share link is one this app does not fetch from: not
    /// http(s), with credentials in it, or pointing back at this computer.
    UnsafeLink => "unsafe_link",
    /// The server no longer accepts the download address inside the link (its signature
    /// expired or was revoked). The sender can make a new link.
    LinkExpired => "link_expired",
    /// An encrypted OpenList link without a public download address: only a device set up
    /// with the sender's OpenList account can receive it.
    LinkNeedsAccount => "link_needs_account",

    // --- This machine ---
    NoSpace => "no_space",
    /// The system's secret store (keychain, Credential Manager) refused or is locked, so a
    /// stored password (storage account, proxy) could not be read or written.
    SecretStoreUnavailable => "secret_store_unavailable",
    /// A file or folder that was to be sent or read does not exist.
    FileNotFound => "file_not_found",
    PermissionDenied => "permission_denied",
    /// The request itself is wrong: nothing to send, an empty folder, a bad argument.
    InvalidInput => "invalid_input",
    /// A setting has a value that cannot be used.
    InvalidConfig => "invalid_config",
    /// Another Lightning (the desktop app, or `lightning daemon`) is running with the same
    /// data directory.
    AlreadyRunning => "already_running",
    /// The file holding this device's identity is damaged.
    IdentityDamaged => "identity_damaged",

    // --- Proxies and the connection test ---
    /// The proxy could not be reached.
    ProxyUnreachable => "proxy_unreachable",
    /// The proxy answered but would not connect (it wants other credentials, or does not
    /// allow the destination).
    ProxyRefused => "proxy_refused",
    /// Nothing was sent: the account's password would have crossed a proxy on another
    /// computer unencrypted (an `http://` server). Use `https://` for the server.
    ProxyCleartextRefused => "proxy_cleartext_refused",
    /// A server could not be reached (from the connection test).
    NetworkUnreachable => "network_unreachable",
    /// Nothing was sent: a `proxy_only` rule applies to the destination and no proxy is
    /// available.
    ProxyBlocked => "proxy_blocked",

    /// Anything else, and what a code from a newer version decodes to.
    #[serde(other)]
    Internal => "internal",
}

impl ErrorCode {
    /// The code of an error: an explicit [`AppError`] anywhere in it wins, then the first
    /// lower-crate error in the chain that has an obvious meaning, otherwise `Internal`.
    pub fn of(err: &anyhow::Error) -> Self {
        // anyhow's own downcast also sees an `AppError` attached as context, which the
        // source chain below does not expose.
        if let Some(app) = err.downcast_ref::<AppError>() {
            return app.code;
        }
        err.chain().find_map(classify).unwrap_or(Self::Internal)
    }

    /// Give `err` this code, keeping its text. Overrides whatever code it had.
    pub fn attach_to(self, err: impl Into<anyhow::Error>) -> anyhow::Error {
        let err = err.into();
        let message = err.to_string();
        // As context, so the original error and its chain stay available for logs.
        err.context(AppError::new(self, message))
    }

    /// The code for a known code string; `Internal` for anything else.
    pub fn from_code(code: &str) -> Self {
        Self::ALL
            .iter()
            .copied()
            .find(|c| c.as_str() == code)
            .unwrap_or(Self::Internal)
    }

    /// The code of a peer's refusal: the `code` it sent if that is one a peer may answer with,
    /// otherwise what its `reason` text says (all a 0.1.0 peer sends). A peer's word is only
    /// taken for what a peer can know, so it cannot make this side report a full disk.
    pub fn from_peer(code: Option<&str>, reason: &str) -> Self {
        const PEER_CODES: &[&str] = &[
            refusal::SHARE_NOT_FOUND,
            refusal::SHARE_EXPIRED,
            refusal::SHARE_REVOKED,
            refusal::DOWNLOAD_LIMIT_REACHED,
            refusal::PASSWORD_REQUIRED,
            refusal::WRONG_PASSWORD,
            refusal::TOO_MANY_ATTEMPTS,
            refusal::DEVICE_NOT_TRUSTED,
            refusal::PEER_REFUSED,
            refusal::UNSUPPORTED,
            refusal::INVITE_EXPIRED,
            refusal::NOT_ALLOWED,
        ];
        match code {
            Some(code) if PEER_CODES.contains(&code) => Self::from_code(code),
            _ => Self::from_peer_reason(reason),
        }
    }

    /// The code behind the free-text `reason` a peer puts in `AuthorizeResponse` and
    /// `OfferResponse`. These are the exact strings 0.1.0 sends, which is all an old peer
    /// gives us; anything unrecognised is a plain refusal.
    pub fn from_peer_reason(reason: &str) -> Self {
        match reason {
            "share not found" => Self::ShareNotFound,
            "share has expired" => Self::ShareExpired,
            "share has been revoked" | "share is no longer active" => Self::ShareRevoked,
            "download limit reached" => Self::DownloadLimitReached,
            "password required" => Self::PasswordRequired,
            "invalid password" => Self::WrongPassword,
            "not a trusted device" => Self::DeviceNotTrusted,
            _ => Self::PeerRefused,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error with its code: what commands hand to the frontend as `{ code, message }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppError {
    pub code: ErrorCode,
    /// English, for logs and as a fallback when the frontend has no text for `code`.
    pub message: String,
    /// The input the error is about, for the UI to point at: a dotted settings key
    /// (`network.custom_relay_url`) or a share policy field (`policy.max_downloads`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            field: None,
        }
    }

    /// The same error, about `field`.
    pub fn for_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AppError {}

impl From<&anyhow::Error> for AppError {
    fn from(err: &anyhow::Error) -> Self {
        let mut app = Self::new(ErrorCode::of(err), err.to_string());
        let field_of = |found: &AppError| found.field.clone();
        app.field = err
            .downcast_ref::<AppError>()
            .and_then(field_of)
            .or_else(|| {
                err.chain()
                    .find_map(|cause| cause.downcast_ref::<AppError>().and_then(field_of))
            });
        app
    }
}

impl From<lightning_proto::PolicyError> for AppError {
    fn from(err: lightning_proto::PolicyError) -> Self {
        Self::new(ErrorCode::InvalidInput, err.message).for_field(err.field)
    }
}

impl From<anyhow::Error> for AppError {
    fn from(err: anyhow::Error) -> Self {
        Self::from(&err)
    }
}

/// Attach a code to the error of a result.
pub trait ResultExt<T> {
    /// Give the error `code`, keeping its text. Overrides whatever code it had.
    fn with_code(self, code: ErrorCode) -> anyhow::Result<T>;

    /// Give the error `code` only if it has none yet, i.e. it would otherwise be `Internal`.
    /// For call sites that know the likely cause of an otherwise opaque failure.
    fn or_code(self, code: ErrorCode) -> anyhow::Result<T>;
}

impl<T, E: Into<anyhow::Error>> ResultExt<T> for Result<T, E> {
    fn with_code(self, code: ErrorCode) -> anyhow::Result<T> {
        self.map_err(|err| code.attach_to(err))
    }

    fn or_code(self, code: ErrorCode) -> anyhow::Result<T> {
        self.map_err(|err| {
            let err = err.into();
            match ErrorCode::of(&err) {
                ErrorCode::Internal => code.attach_to(err),
                _ => err,
            }
        })
    }
}

fn classify(err: &(dyn std::error::Error + 'static)) -> Option<ErrorCode> {
    if let Some(app) = err.downcast_ref::<AppError>() {
        return Some(app.code);
    }
    if let Some(err) = err.downcast_ref::<StorageError>() {
        return storage_code(err);
    }
    if let Some(err) = err.downcast_ref::<NetError>() {
        return net_code(err);
    }
    if let Some(err) = err.downcast_ref::<ControlError>() {
        return Some(control_code(err));
    }
    if let Some(rejected) = err.downcast_ref::<ContentRejected>() {
        return Some(match rejected {
            ContentRejected::Mismatch => ErrorCode::OfferMismatch,
            ContentRejected::TooLarge { .. } => ErrorCode::TooLarge,
        });
    }
    if let Some(err) = err.downcast_ref::<TicketError>() {
        return Some(match err {
            TicketError::UnsupportedVersion => ErrorCode::UnsupportedTicket,
            _ => ErrorCode::InvalidTicket,
        });
    }
    if let Some(err) = err.downcast_ref::<CipherError>() {
        return cipher_code(err);
    }
    err.downcast_ref::<std::io::Error>().and_then(io_code)
}

fn storage_code(err: &StorageError) -> Option<ErrorCode> {
    Some(match err {
        StorageError::NotConfigured => ErrorCode::StorageNotConfigured,
        StorageError::InvalidUrl(_) => ErrorCode::InvalidConfig,
        StorageError::Unauthorized => ErrorCode::StorageAuthFailed,
        // The only remote objects are share archives: gone means deleted, revoked or expired.
        StorageError::NotFound(_) => ErrorCode::ShareNotFound,
        StorageError::HttpStatus { status: 507, .. } => ErrorCode::NoSpace,
        StorageError::HttpStatus { .. } => ErrorCode::StorageServerError,
        StorageError::Network(err) if err.is_timeout() => ErrorCode::Timeout,
        StorageError::Network(_) => ErrorCode::StorageUnreachable,
        StorageError::Io(err) => return io_code(err),
        StorageError::Crypto(err) => return cipher_code(err),
        StorageError::ArchiveRejected(_) => ErrorCode::ArchiveRejected,
        StorageError::UnsafeUrl(_) => ErrorCode::UnsafeLink,
        StorageError::LinkExpired => ErrorCode::LinkExpired,
        StorageError::Remote(_) => ErrorCode::StorageServerError,
        // Settings or UI offered a plain link on storage that cannot issue one.
        StorageError::LinksUnsupported => ErrorCode::InvalidInput,
        StorageError::CleartextThroughProxy(_) => ErrorCode::ProxyCleartextRefused,
        StorageError::Database(_) | StorageError::Json(_) | StorageError::Zip(_) => return None,
    })
}

fn cipher_code(err: &CipherError) -> Option<ErrorCode> {
    match err {
        CipherError::Io(err) => io_code(err),
        _ => Some(ErrorCode::DecryptFailed),
    }
}

fn net_code(err: &NetError) -> Option<ErrorCode> {
    match err {
        NetError::InvalidTicket(_) => Some(ErrorCode::InvalidTicket),
        NetError::Unauthorized(reason) => Some(ErrorCode::from_peer_reason(reason)),
        NetError::Refused { code, reason } => Some(ErrorCode::from_peer(Some(code), reason)),
        NetError::InvalidPath(_) => Some(ErrorCode::InvalidInput),
        NetError::Io(err) => io_code(err),
        // Never reached, or reached and then lost: either way the other device is not there.
        NetError::Connect(_) | NetError::Timeout(NetStage::Connect) | NetError::Transfer(_) => {
            Some(ErrorCode::PeerUnreachable)
        }
        // There, and not answering.
        NetError::Timeout(NetStage::Authorize | NetStage::Transfer) => Some(ErrorCode::Timeout),
        // Complete and verified, and still not something to unpack: as good as a bad link.
        NetError::InvalidContent(_) => Some(ErrorCode::InvalidTicket),
        // This machine's disk, with the reason the file system gave: full, not permitted.
        NetError::Export(err) | NetError::Store(err) => io_code(err),
        NetError::StoreInUse => Some(ErrorCode::AlreadyRunning),
        NetError::KeyDamaged { .. } => Some(ErrorCode::IdentityDamaged),
        // Text only: could be the network or the local blob store. The call site knows
        // which and says so with `or_code`.
        NetError::Iroh(_) | NetError::Other(_) => None,
    }
}

fn control_code(err: &ControlError) -> ErrorCode {
    match err {
        ControlError::Unreachable(_) => ErrorCode::PeerUnreachable,
        ControlError::Timeout => ErrorCode::Timeout,
        ControlError::Refused(_) | ControlError::InvalidReply(_) => ErrorCode::PeerRefused,
        ControlError::NotPaired => ErrorCode::DeviceNotTrusted,
        // Only the clipboard asks for the LAN, and its failures are not shown one by one.
        ControlError::NotOnLan => ErrorCode::PeerRefused,
    }
}

fn io_code(err: &std::io::Error) -> Option<ErrorCode> {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Some(ErrorCode::NoSpace),
        ErrorKind::NotFound => Some(ErrorCode::FileNotFound),
        ErrorKind::PermissionDenied => Some(ErrorCode::PermissionDenied),
        ErrorKind::TimedOut => Some(ErrorCode::Timeout),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn codes_serialize_as_their_snake_case_names() {
        for code in ErrorCode::ALL {
            let json = serde_json::to_value(code).unwrap();
            assert_eq!(json, code.as_str());
            assert_eq!(serde_json::from_value::<ErrorCode>(json).unwrap(), *code);
            assert_eq!(ErrorCode::from_code(code.as_str()), *code);
            assert_eq!(code.to_string(), code.as_str());
            assert!(
                code.as_str()
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_'),
                "{code} is not snake_case"
            );
        }
        let mut names: Vec<_> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ErrorCode::ALL.len(), "duplicate code string");
    }

    #[test]
    fn a_code_from_a_newer_version_decodes_as_internal() {
        let code: ErrorCode = serde_json::from_str(r#""quantum_tunnel_collapsed""#).unwrap();
        assert_eq!(code, ErrorCode::Internal);
        assert_eq!(ErrorCode::from_code("nope"), ErrorCode::Internal);
    }

    #[test]
    fn app_error_is_code_and_message_for_the_frontend() {
        let err = AppError::new(ErrorCode::WrongPassword, "invalid password");
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "code": "wrong_password", "message": "invalid password" })
        );
        assert_eq!(err.to_string(), "invalid password");
    }

    #[test]
    fn an_explicit_code_is_found_anywhere_in_the_error() {
        // As the error itself.
        let root = anyhow::Error::new(AppError::new(ErrorCode::DeviceNotFound, "no such device"));
        assert_eq!(ErrorCode::of(&root), ErrorCode::DeviceNotFound);

        // Buried under context added on the way up.
        let buried = root.context("could not send").context("command failed");
        assert_eq!(ErrorCode::of(&buried), ErrorCode::DeviceNotFound);
        assert_eq!(AppError::from(&buried).message, "command failed");

        // Attached to an error that had none.
        let tagged = Err::<(), _>(anyhow::anyhow!("ping timed out"))
            .with_code(ErrorCode::PeerUnreachable)
            .unwrap_err();
        assert_eq!(ErrorCode::of(&tagged), ErrorCode::PeerUnreachable);
        assert_eq!(tagged.to_string(), "ping timed out");
        let tagged = tagged.context("while sending to PC");
        assert_eq!(ErrorCode::of(&tagged), ErrorCode::PeerUnreachable);

        // Wrapped inside a lower crate's error type.
        let wrapped: anyhow::Error = NetError::Other(anyhow::Error::new(AppError::new(
            ErrorCode::Timeout,
            "slow",
        )))
        .into();
        assert_eq!(ErrorCode::of(&wrapped), ErrorCode::Timeout);
    }

    #[test]
    fn an_error_without_a_code_is_internal() {
        let err = anyhow::anyhow!("something odd").context("more");
        assert_eq!(ErrorCode::of(&err), ErrorCode::Internal);
        let app = AppError::from(err);
        assert_eq!(app.code, ErrorCode::Internal);
        assert_eq!(app.message, "more");
    }

    #[test]
    fn with_code_overrides_and_or_code_only_fills_in() {
        let not_configured = || Err::<(), _>(StorageError::NotConfigured);

        let kept = not_configured()
            .or_code(ErrorCode::PeerUnreachable)
            .unwrap_err();
        assert_eq!(ErrorCode::of(&kept), ErrorCode::StorageNotConfigured);

        let overridden = not_configured()
            .with_code(ErrorCode::InvalidConfig)
            .unwrap_err();
        assert_eq!(ErrorCode::of(&overridden), ErrorCode::InvalidConfig);
        assert_eq!(overridden.to_string(), "storage backend not configured");

        let filled = Err::<(), _>(NetError::Iroh("connect failed".into()))
            .or_code(ErrorCode::PeerUnreachable)
            .unwrap_err();
        assert_eq!(ErrorCode::of(&filled), ErrorCode::PeerUnreachable);
    }

    #[test]
    fn lower_crate_errors_classify_without_any_tagging() {
        let code = |err: anyhow::Error| ErrorCode::of(&err);

        assert_eq!(
            code(StorageError::NotConfigured.into()),
            ErrorCode::StorageNotConfigured
        );
        assert_eq!(
            code(StorageError::Unauthorized.into()),
            ErrorCode::StorageAuthFailed
        );
        assert_eq!(
            code(StorageError::NotFound("drop/x".into()).into()),
            ErrorCode::ShareNotFound
        );
        assert_eq!(
            code(
                StorageError::HttpStatus {
                    status: 502,
                    message: "bad gateway".into()
                }
                .into()
            ),
            ErrorCode::StorageServerError
        );
        assert_eq!(
            code(
                StorageError::HttpStatus {
                    status: 507,
                    message: "full".into()
                }
                .into()
            ),
            ErrorCode::NoSpace
        );
        assert_eq!(
            code(StorageError::Crypto(CipherError::AuthenticationFailed(3)).into()),
            ErrorCode::DecryptFailed
        );
        assert_eq!(
            code(StorageError::InvalidUrl("no scheme".into()).into()),
            ErrorCode::InvalidConfig
        );
        assert_eq!(
            code(StorageError::Zip("bad".into()).into()),
            ErrorCode::Internal
        );
        assert_eq!(
            code(StorageError::ArchiveRejected("bomb".into()).into()),
            ErrorCode::ArchiveRejected
        );
        assert_eq!(
            code(StorageError::UnsafeUrl("loopback".into()).into()),
            ErrorCode::UnsafeLink
        );
        assert_eq!(
            code(StorageError::LinkExpired.into()),
            ErrorCode::LinkExpired
        );
        assert_eq!(
            code(StorageError::Remote("short upload".into()).into()),
            ErrorCode::StorageServerError
        );

        assert_eq!(
            code(TicketError::InvalidPrefix.into()),
            ErrorCode::InvalidTicket
        );
        assert_eq!(
            code(TicketError::Malformed.into()),
            ErrorCode::InvalidTicket
        );
        assert_eq!(
            code(TicketError::UnsupportedVersion.into()),
            ErrorCode::UnsupportedTicket
        );
        assert_eq!(
            code(NetError::InvalidTicket("bad".into()).into()),
            ErrorCode::InvalidTicket
        );
        assert_eq!(
            code(NetError::Unauthorized("invalid password".into()).into()),
            ErrorCode::WrongPassword
        );
        assert_eq!(
            code(NetError::Unauthorized("denied by sender".into()).into()),
            ErrorCode::PeerRefused
        );
        assert_eq!(
            code(NetError::Iroh("who knows".into()).into()),
            ErrorCode::Internal
        );

        // A download says where it failed, so that "the other device is gone" and "this
        // disk is full" are not the same message.
        let disk = |kind| std::io::Error::new(kind, "x");
        let cases = [
            (
                NetError::Connect("no route".into()),
                ErrorCode::PeerUnreachable,
            ),
            (
                NetError::Timeout(NetStage::Connect),
                ErrorCode::PeerUnreachable,
            ),
            (NetError::Timeout(NetStage::Authorize), ErrorCode::Timeout),
            (NetError::Timeout(NetStage::Transfer), ErrorCode::Timeout),
            (
                NetError::Transfer("connection lost".into()),
                ErrorCode::PeerUnreachable,
            ),
            (
                NetError::InvalidContent("malformed collection".into()),
                ErrorCode::InvalidTicket,
            ),
            (
                NetError::Export(disk(std::io::ErrorKind::StorageFull)),
                ErrorCode::NoSpace,
            ),
            (
                NetError::Export(disk(std::io::ErrorKind::PermissionDenied)),
                ErrorCode::PermissionDenied,
            ),
            (
                NetError::Store(disk(std::io::ErrorKind::StorageFull)),
                ErrorCode::NoSpace,
            ),
            // A local failure of a kind without a code is at least not blamed on the peer.
            (
                NetError::Export(disk(std::io::ErrorKind::Other)),
                ErrorCode::Internal,
            ),
            (NetError::StoreInUse, ErrorCode::AlreadyRunning),
            (
                NetError::KeyDamaged { found: 7 },
                ErrorCode::IdentityDamaged,
            ),
        ];
        for (err, expected) in cases {
            let text = err.to_string();
            assert_eq!(code(err.into()), expected, "{text}");
        }

        let io = |kind| std::io::Error::new(kind, "x");
        assert_eq!(
            code(io(std::io::ErrorKind::StorageFull).into()),
            ErrorCode::NoSpace
        );
        assert_eq!(
            code(io(std::io::ErrorKind::NotFound).into()),
            ErrorCode::FileNotFound
        );
        assert_eq!(
            code(StorageError::Io(io(std::io::ErrorKind::PermissionDenied)).into()),
            ErrorCode::PermissionDenied
        );
        // Still found when the caller wrapped it in context.
        let wrapped = Err::<(), _>(io(std::io::ErrorKind::StorageFull))
            .context("writing the download")
            .unwrap_err();
        assert_eq!(code(wrapped), ErrorCode::NoSpace);
    }

    #[test]
    fn a_peers_code_is_preferred_and_only_believed_for_what_a_peer_can_know() {
        // Every code the wire protocol defines is one this side has a text for.
        for code in [
            refusal::SHARE_NOT_FOUND,
            refusal::SHARE_EXPIRED,
            refusal::SHARE_REVOKED,
            refusal::DOWNLOAD_LIMIT_REACHED,
            refusal::PASSWORD_REQUIRED,
            refusal::WRONG_PASSWORD,
            refusal::TOO_MANY_ATTEMPTS,
            refusal::DEVICE_NOT_TRUSTED,
            refusal::PEER_REFUSED,
            refusal::UNSUPPORTED,
        ] {
            let parsed = ErrorCode::from_peer(Some(code), "some text");
            assert_eq!(parsed.as_str(), code);
            assert_ne!(parsed, ErrorCode::Internal);
        }
        // The code wins over the text.
        assert_eq!(
            ErrorCode::from_peer(Some("too_many_attempts"), "invalid password"),
            ErrorCode::TooManyAttempts
        );
        // No code (a 0.1.0 peer), or one this version does not know: the text decides.
        assert_eq!(
            ErrorCode::from_peer(None, "invalid password"),
            ErrorCode::WrongPassword
        );
        assert_eq!(
            ErrorCode::from_peer(Some("moon_phase_wrong"), "share has expired"),
            ErrorCode::ShareExpired
        );
        // A code about this machine is not the peer's to give.
        assert_eq!(
            ErrorCode::from_peer(Some("no_space"), "anything"),
            ErrorCode::PeerRefused
        );
        assert_eq!(
            ErrorCode::from_peer(Some("internal"), "anything"),
            ErrorCode::PeerRefused
        );

        let refused: anyhow::Error = NetError::Refused {
            code: "too_many_attempts".into(),
            reason: "too many password attempts".into(),
        }
        .into();
        assert_eq!(ErrorCode::of(&refused), ErrorCode::TooManyAttempts);
        assert_eq!(
            refused.to_string(),
            "share authorization rejected: too many password attempts"
        );
    }

    #[test]
    fn control_channel_failures_say_whether_the_peer_was_there() {
        let code =
            |err: ControlError| ErrorCode::of(&anyhow::Error::from(NetError::Other(err.into())));
        assert_eq!(
            code(ControlError::Unreachable("no route".into())),
            ErrorCode::PeerUnreachable
        );
        assert_eq!(code(ControlError::Timeout), ErrorCode::Timeout);
        assert_eq!(code(ControlError::Refused("busy")), ErrorCode::PeerRefused);
        assert_eq!(
            code(ControlError::InvalidReply("not a control message")),
            ErrorCode::PeerRefused
        );
    }

    #[test]
    fn peer_reasons_from_0_1_0_map_to_codes() {
        let cases = [
            ("share not found", ErrorCode::ShareNotFound),
            ("share is no longer active", ErrorCode::ShareRevoked),
            ("share has been revoked", ErrorCode::ShareRevoked),
            ("share has expired", ErrorCode::ShareExpired),
            ("download limit reached", ErrorCode::DownloadLimitReached),
            ("invalid password", ErrorCode::WrongPassword),
            ("password required", ErrorCode::PasswordRequired),
            ("not a trusted device", ErrorCode::DeviceNotTrusted),
            (
                "this device does not accept files automatically",
                ErrorCode::PeerRefused,
            ),
            ("anything else", ErrorCode::PeerRefused),
        ];
        for (reason, expected) in cases {
            assert_eq!(ErrorCode::from_peer_reason(reason), expected, "{reason}");
        }
    }
}
