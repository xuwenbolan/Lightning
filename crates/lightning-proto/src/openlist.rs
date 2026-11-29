//! What a share remembers about its copy on OpenList, as part of [`ShareRecord`].
//!
//! [`ShareRecord`]: crate::ShareRecord

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The remote side of a share that was archived to OpenList. Stored inside the share's row
/// and sent to the frontend with it; every field has a default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenListShareState {
    /// Which OpenList account holds the copy: a fingerprint of the address, folder and user
    /// name it was uploaded with (never the password). Deleting the copy later is only
    /// attempted against the same account; a "not found" from another one proves nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Whether the link carries a server-signed download address, so that anyone who has
    /// the link can fetch the file. `false` for an encrypted archive whose server would not
    /// sign one: such a link only works on devices that use the same OpenList account.
    pub public_link: bool,
    /// Set from the moment the share stops (revoked or expired) until its remote copy is
    /// known to be gone. While it is set, the file may still be downloadable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<RemoteCleanup>,
}

/// A remote copy that still has to be deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteCleanup {
    pub state: RemoteCleanupState,
    /// Failed attempts so far.
    #[serde(default)]
    pub attempts: u32,
    /// Why the last attempt failed, as an error code (`openlist_unreachable`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Not tried again before this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteCleanupState {
    /// The delete has not succeeded yet and is retried in the background.
    Pending,
    /// Retrying is pointless: OpenList is no longer configured, or is now a different
    /// account. The copy may remain until it is deleted by hand or the settings are put back.
    Abandoned,
}

impl RemoteCleanup {
    /// A delete that is due now.
    pub fn pending() -> Self {
        Self {
            state: RemoteCleanupState::Pending,
            attempts: 0,
            last_error: None,
            next_attempt_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stored_shape_is_what_the_frontend_mirrors() {
        let state = OpenListShareState {
            origin: Some("0123abcd".into()),
            public_link: true,
            cleanup: Some(RemoteCleanup {
                state: RemoteCleanupState::Pending,
                attempts: 2,
                last_error: Some("openlist_unreachable".into()),
                next_attempt_at: None,
            }),
        };
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "origin": "0123abcd",
                "public_link": true,
                "cleanup": {
                    "state": "pending",
                    "attempts": 2,
                    "last_error": "openlist_unreachable"
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<OpenListShareState>(json).unwrap(),
            state
        );

        // Nothing but what is set is written, and a row that says nothing still reads.
        assert_eq!(
            serde_json::to_value(OpenListShareState::default()).unwrap(),
            serde_json::json!({ "public_link": false })
        );
        let empty: OpenListShareState = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, OpenListShareState::default());
        let abandoned: RemoteCleanup = serde_json::from_str(r#"{"state":"abandoned"}"#).unwrap();
        assert_eq!(abandoned.state, RemoteCleanupState::Abandoned);
        assert_eq!(abandoned.attempts, 0);
    }
}
