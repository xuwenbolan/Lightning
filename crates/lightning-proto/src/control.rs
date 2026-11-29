use crate::clipboard::ClipboardItem;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const CONTROL_ALPN: &[u8] = b"lightning/ctrl/1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    LanDirect,
    P2pDirect,
    Relay,
    OpenList,
    LanBridge,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Queued,
    Connecting,
    Transferring,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferProgressEvent {
    pub task_id: Uuid,
    pub direction: TransferDirection,
    pub name: String,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
    pub state: TransferState,
    pub error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Messages exchanged over the `lightning/ctrl/1` ALPN control stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    AuthorizeShare {
        share_id: Uuid,
        password: Option<String>,
    },
    AuthorizeResponse {
        allowed: bool,
        reason: Option<String>,
        remaining_downloads: Option<u32>,
    },
    ClipboardPush(ClipboardItem),
    ClipboardAck {
        item_id: Uuid,
    },
    Ping {
        ts_ms: u64,
    },
    Pong {
        ts_ms: u64,
    },
}
