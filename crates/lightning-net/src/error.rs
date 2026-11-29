use std::fmt;
use thiserror::Error;

/// How far a download had got when the peer went quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetStage {
    /// Reaching the peer at all.
    Connect,
    /// Waiting for its answer to the authorisation request.
    Authorize,
    /// Receiving the data.
    Transfer,
}

impl fmt::Display for NetStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NetStage::Connect => "connecting",
            NetStage::Authorize => "waiting for the sender's answer",
            NetStage::Transfer => "receiving data",
        })
    }
}

#[derive(Debug, Error)]
pub enum NetError {
    /// Something in iroh failed that no caller needs to tell apart: binding the endpoint,
    /// shutting down, the blob store while seeding.
    #[error("iroh error: {0}")]
    Iroh(String),
    #[error("invalid ticket: {0}")]
    InvalidTicket(String),
    #[error("share authorization rejected: {0}")]
    Unauthorized(String),
    /// Like `Unauthorized`, from a sender that also says why in a machine-readable `code`
    /// (one of `lightning_proto::refusal`).
    #[error("share authorization rejected: {reason}")]
    Refused { code: String, reason: String },
    #[error("invalid path in collection: {0}")]
    InvalidPath(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("anyhow error: {0}")]
    Other(#[from] anyhow::Error),

    // What a download can run into, one variant per thing the user can do about it.
    /// The peer could not be reached: offline, asleep, no route.
    #[error("could not connect to the peer: {0}")]
    Connect(String),
    /// The peer was reached and then stopped answering.
    #[error("the peer stopped responding while {0}")]
    Timeout(NetStage),
    /// The connection broke, or the peer sent something else than it promised.
    #[error("the transfer broke off: {0}")]
    Transfer(String),
    /// What arrived is complete and verified but is not a share this app can unpack.
    #[error("the received content is not a valid share: {0}")]
    InvalidContent(String),
    /// Writing the received files to the destination failed (disk full, no permission, ...).
    #[error("could not save the download: {0}")]
    Export(#[source] std::io::Error),
    /// The local blob store failed while holding the download (the data directory's disk
    /// is full, for one).
    #[error("the local blob store failed: {0}")]
    Store(#[source] std::io::Error),

    // What starting a node can run into.
    /// Another running instance has this data directory's blob store open.
    #[error("the blob store is in use by another running instance of Lightning")]
    StoreInUse,
    /// `node.key` exists but does not hold a key. Never answered by generating a new one:
    /// that would silently change this device's identity.
    #[error("the node key file is damaged ({found} bytes where 32 are expected)")]
    KeyDamaged { found: u64 },
}
