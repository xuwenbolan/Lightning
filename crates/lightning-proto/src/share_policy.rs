//! What a share policy may say. Checked where shares are created, so that a share never
//! looks active while it can never be downloaded (a limit of 0, an expiry in the past), and
//! no input can make the app panic on time arithmetic.

use crate::share::SharePolicy;
use chrono::{DateTime, Duration, Utc};
use thiserror::Error;

/// The longest a share can be set to last.
pub const MAX_SHARE_TTL_HOURS: u32 = 24 * 366;
/// The highest download limit a share can have.
pub const MAX_SHARE_DOWNLOADS: u32 = 100_000;

/// A policy value that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct PolicyError {
    /// `policy.expires_at`, `policy.max_downloads` or `policy.password_hash`.
    pub field: &'static str,
    /// English, for logs and as the UI's fallback text.
    pub message: String,
}

impl PolicyError {
    fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

impl SharePolicy {
    /// The expiry `hours` from `now`, for a share that should last that long. Refuses 0 and
    /// anything over [`MAX_SHARE_TTL_HOURS`].
    pub fn expiry_in_hours(hours: u32, now: DateTime<Utc>) -> Result<DateTime<Utc>, PolicyError> {
        if hours == 0 || hours > MAX_SHARE_TTL_HOURS {
            return Err(ttl_out_of_range());
        }
        now.checked_add_signed(Duration::hours(i64::from(hours)))
            .ok_or_else(ttl_out_of_range)
    }

    /// Refuse a policy for a new share that could never be downloaded or would outlive any
    /// sensible lifetime.
    pub fn check_new(&self, now: DateTime<Utc>) -> Result<(), PolicyError> {
        if let Some(expires_at) = self.expires_at {
            if expires_at <= now {
                return Err(PolicyError::new(
                    "policy.expires_at",
                    "the share would already have expired",
                ));
            }
            let latest = now.checked_add_signed(Duration::hours(i64::from(MAX_SHARE_TTL_HOURS)));
            if latest.is_none_or(|latest| expires_at > latest) {
                return Err(ttl_out_of_range());
            }
        }
        if let Some(max) = self.max_downloads {
            if max == 0 || max > MAX_SHARE_DOWNLOADS {
                return Err(PolicyError::new(
                    "policy.max_downloads",
                    format!("the download limit must be between 1 and {MAX_SHARE_DOWNLOADS}"),
                ));
            }
        }
        if self
            .password_hash
            .as_deref()
            .is_some_and(|hash| hash.trim().is_empty())
        {
            return Err(PolicyError::new(
                "policy.password_hash",
                "the password cannot be empty",
            ));
        }
        Ok(())
    }
}

fn ttl_out_of_range() -> PolicyError {
    PolicyError::new(
        "policy.expires_at",
        format!("a share can last between 1 hour and {MAX_SHARE_TTL_HOURS} hours"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policies_that_could_never_be_downloaded_are_refused() {
        let now = Utc::now();
        let check = |policy: SharePolicy| policy.check_new(now).map_err(|e| e.field);

        assert_eq!(check(SharePolicy::default()), Ok(()));
        let fine = SharePolicy {
            expires_at: Some(now + Duration::hours(1)),
            max_downloads: Some(1),
            password_hash: Some("$argon2id$v=19$...".into()),
            burn_after_read: true,
        };
        assert_eq!(check(fine.clone()), Ok(()));

        for (field, policy) in [
            (
                "policy.expires_at",
                SharePolicy {
                    expires_at: Some(now),
                    ..fine.clone()
                },
            ),
            (
                "policy.expires_at",
                SharePolicy {
                    expires_at: Some(now - Duration::hours(3)),
                    ..fine.clone()
                },
            ),
            (
                "policy.expires_at",
                SharePolicy {
                    expires_at: Some(now + Duration::hours(i64::from(MAX_SHARE_TTL_HOURS) + 1)),
                    ..fine.clone()
                },
            ),
            (
                "policy.expires_at",
                SharePolicy {
                    expires_at: Some(DateTime::<Utc>::MAX_UTC),
                    ..fine.clone()
                },
            ),
            (
                "policy.max_downloads",
                SharePolicy {
                    max_downloads: Some(0),
                    ..fine.clone()
                },
            ),
            (
                "policy.max_downloads",
                SharePolicy {
                    max_downloads: Some(u32::MAX),
                    ..fine.clone()
                },
            ),
            (
                "policy.password_hash",
                SharePolicy {
                    password_hash: Some(" ".into()),
                    ..fine.clone()
                },
            ),
        ] {
            assert_eq!(check(policy.clone()), Err(field), "{policy:?}");
        }
    }

    #[test]
    fn expiry_from_hours_never_panics() {
        let now = Utc::now();
        assert_eq!(
            SharePolicy::expiry_in_hours(2, now),
            Ok(now + Duration::hours(2))
        );
        let longest = SharePolicy::expiry_in_hours(MAX_SHARE_TTL_HOURS, now).unwrap();
        assert!(SharePolicy {
            expires_at: Some(longest),
            ..Default::default()
        }
        .check_new(now)
        .is_ok());
        for hours in [0, MAX_SHARE_TTL_HOURS + 1, u32::MAX] {
            assert!(SharePolicy::expiry_in_hours(hours, now).is_err(), "{hours}");
        }
        // Near the end of time, arithmetic that would overflow is an error, not a panic.
        assert!(SharePolicy::expiry_in_hours(1, DateTime::<Utc>::MAX_UTC).is_err());
    }
}
