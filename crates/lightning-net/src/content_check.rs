//! Limits a receiver puts on a share before fetching it: at most so many bytes, or exactly
//! what an offer said it contains.
//!
//! An offer's summary and an authorisation's sizes are the sender's word. What is checked here
//! is the content itself: the sizes of a collection's files are proven by the provider (each
//! child's last chunk carries its length), and the hash in the ticket fixes the content, so a
//! fetch that starts after the check passes cannot bring more than was checked.

#[cfg(test)]
use crate::error::NetError;
#[cfg(test)]
use iroh::endpoint::Connection;
#[cfg(test)]
use iroh_blobs::{get::request::get_hash_seq_and_sizes, Hash};
use thiserror::Error;

/// The longest list of children read for a check: 32 bytes per file, so about 260 000 files.
/// A collection that claims more is not looked at further.
#[cfg(test)]
const MAX_HASH_SEQ_BYTES: u64 = 8 * 1024 * 1024;

/// What a receiver will take. The default takes anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContentLimits {
    /// The files may add up to this many bytes at most.
    pub max_bytes: Option<u64>,
    /// The content must be exactly this.
    pub expect: Option<ExpectedContent>,
}

/// What an offer said it contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpectedContent {
    pub total_bytes: u64,
    pub file_count: u32,
}

/// Why a share was not fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ContentRejected {
    #[error("the files are not the ones that were offered")]
    Mismatch,
    /// With what the content proved to be, so that it can be asked about instead.
    #[error("the files are larger than this device takes without asking")]
    TooLarge { total_bytes: u64, file_count: u32 },
}

impl ContentLimits {
    pub fn is_unlimited(&self) -> bool {
        self.max_bytes.is_none() && self.expect.is_none()
    }

    /// Judge a share by the sizes of its files, in collection order.
    pub fn check(&self, file_sizes: &[u64]) -> Result<(), ContentRejected> {
        if self.is_unlimited() {
            return Ok(());
        }
        // Sums past u64 and counts past u32 are kept at the ceiling: larger than any limit,
        // and equal to no claim an offer can make.
        let total = file_sizes
            .iter()
            .try_fold(0u64, |sum, size| sum.checked_add(*size));
        let count = u32::try_from(file_sizes.len()).ok();
        if let Some(expect) = self.expect {
            if count != Some(expect.file_count) || total != Some(expect.total_bytes) {
                return Err(ContentRejected::Mismatch);
            }
        }
        let total = total.unwrap_or(u64::MAX);
        if self.max_bytes.is_some_and(|max| total > max) {
            return Err(ContentRejected::TooLarge {
                total_bytes: total,
                file_count: count.unwrap_or(u32::MAX),
            });
        }
        Ok(())
    }
}

/// Check the collection `hash` on `conn` against `limits` before anything is fetched. A
/// rejection is a `NetError::Other` holding a [`ContentRejected`].
///
/// Downloads check the sizes their first request of every try proves (`download.rs`); this
/// stand-alone probe stays for the tests that a size check is not metered as sending.
#[cfg(test)]
pub(crate) async fn check_content(
    conn: &Connection,
    hash: Hash,
    limits: &ContentLimits,
) -> Result<(), NetError> {
    if limits.is_unlimited() {
        return Ok(());
    }
    let (_, sizes) = get_hash_seq_and_sizes(conn, &hash, MAX_HASH_SEQ_BYTES, None)
        .await
        .map_err(|e| NetError::Iroh(format!("could not read the share's sizes: {e}")))?;
    // A collection's first child is its list of names; the files follow.
    let files = sizes.get(1..).unwrap_or_default();
    limits
        .check(files)
        .map_err(|rejected| NetError::Other(rejected.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_judge_the_real_sizes() {
        assert!(ContentLimits::default().check(&[u64::MAX, 1]).is_ok());

        let capped = ContentLimits {
            max_bytes: Some(10),
            expect: None,
        };
        assert_eq!(capped.check(&[4, 6]), Ok(()));
        assert_eq!(
            capped.check(&[4, 7]),
            Err(ContentRejected::TooLarge {
                total_bytes: 11,
                file_count: 2
            })
        );
        assert_eq!(
            capped.check(&[u64::MAX, 1]),
            Err(ContentRejected::TooLarge {
                total_bytes: u64::MAX,
                file_count: 2
            })
        );

        let offered = ContentLimits {
            max_bytes: None,
            expect: Some(ExpectedContent {
                total_bytes: 10,
                file_count: 2,
            }),
        };
        assert_eq!(offered.check(&[4, 6]), Ok(()));
        assert_eq!(offered.check(&[10]), Err(ContentRejected::Mismatch));
        assert_eq!(offered.check(&[4, 5]), Err(ContentRejected::Mismatch));
        // An offer of nothing is held to that, too.
        let nothing = ContentLimits {
            max_bytes: None,
            expect: Some(ExpectedContent {
                total_bytes: 0,
                file_count: 0,
            }),
        };
        assert_eq!(nothing.check(&[]), Ok(()));
        assert_eq!(nothing.check(&[1]), Err(ContentRejected::Mismatch));
    }
}
