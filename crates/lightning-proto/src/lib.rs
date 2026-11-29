pub mod clipboard;
pub mod contact;
pub mod control;
pub mod device;
pub mod invite;
pub mod offer;
pub mod openlist;
pub mod outbox;
pub mod peer;
pub mod share;
pub mod share_link;
pub mod share_policy;
pub mod telemetry;

pub use clipboard::*;
pub use contact::*;
pub use control::*;
pub use device::*;
pub use invite::*;
pub use offer::*;
pub use openlist::*;
pub use outbox::*;
pub use peer::*;
pub use share::*;
pub use share_link::*;
pub use share_policy::*;
pub use telemetry::*;

/// The HTTP `User-Agent` of every request Lightning makes itself (OpenList, links it fetches,
/// telemetry). One place, built from the crate version, so a release bump cannot leave a
/// stale literal behind.
pub const USER_AGENT: &str = concat!("Lightning/", env!("CARGO_PKG_VERSION"));
