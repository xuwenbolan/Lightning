//! The error every command rejects with: the core's `AppError`, serialized as
//! `{ code, message, field? }`. The frontend maps `code` to localized text (`lib/errors.ts`);
//! `message` is English, for the details disclosure and the log.
//!
//! The core's own failures already carry their code (`AppError::from(anyhow::Error)`). What
//! this module adds are the codes of the shell's own failures: arguments the shell refused
//! (`validate::Invalid`), the startup gate, the login item, the updater, the file manager.

pub use lightning_core::{AppError, ErrorCode};

use crate::validate::Invalid;

/// What every command returns.
pub type CmdResult<T> = Result<T, AppError>;

/// A failure with no more specific code than "something went wrong".
pub fn internal(message: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::Internal, message)
}

/// An argument the shell refused, with the code `validate` chose for it.
impl From<Invalid> for AppError {
    fn from(invalid: Invalid) -> Self {
        AppError::new(ErrorCode::from_code(invalid.code), invalid.message)
    }
}

/// A core (or any other) error, keeping the code it carries or the one its type implies
/// (`std::io::Error` and the lower crates' errors are classified). For `map_err`.
pub fn core(err: impl Into<anyhow::Error>) -> AppError {
    AppError::from(err.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_argument_keeps_its_code() {
        let invalid = Invalid {
            code: "invalid_ticket",
            message: "the link is empty".into(),
        };
        let err = AppError::from(invalid);
        assert_eq!(err.code, ErrorCode::InvalidTicket);
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({ "code": "invalid_ticket", "message": "the link is empty" })
        );
    }

    #[test]
    fn every_code_the_shell_validates_with_is_a_core_code() {
        // `ErrorCode::from_code` turns an unknown string into `internal`; a typo in
        // `validate.rs` would silently lose its meaning.
        for code in crate::validate::CODES {
            assert_eq!(ErrorCode::from_code(code).as_str(), *code, "{code}");
        }
    }

    #[test]
    fn a_core_error_keeps_its_code() {
        let err = anyhow::Error::from(AppError::new(ErrorCode::OfferNotFound, "gone"));
        assert_eq!(core(err).code, ErrorCode::OfferNotFound);
    }
}
