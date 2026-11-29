use crate::node::classify_connection;
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr,
};
use lightning_proto::{ChannelKind, ClipboardItem, ControlMessage, CONTROL_ALPN};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tracing::{debug, warn};
use uuid::Uuid;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Application-level delegate invoked on incoming `lightning/ctrl/1` control messages.
pub trait ControlDelegate: Send + Sync + std::fmt::Debug {
    fn on_authorize_share<'a>(
        &'a self,
        remote_node_id: String,
        share_id: Uuid,
        password: Option<String>,
    ) -> BoxFuture<'a, ControlMessage>;

    fn on_clipboard_push<'a>(
        &'a self,
        remote_node_id: String,
        item: ClipboardItem,
    ) -> BoxFuture<'a, bool>;

    /// A peer offers a share for us to fetch. Rejected unless the application says otherwise.
    fn on_share_offer<'a>(
        &'a self,
        _remote_node_id: String,
        _ticket_uri: String,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async {
            ControlMessage::OfferResponse {
                accepted: false,
                reason: Some("offers are not accepted here".into()),
            }
        })
    }
}

/// Default permissive/no-op control delegate for standalone CLI / testing.
#[derive(Debug, Default)]
pub struct NoopControlDelegate;

impl ControlDelegate for NoopControlDelegate {
    fn on_authorize_share<'a>(
        &'a self,
        _remote_node_id: String,
        _share_id: Uuid,
        _password: Option<String>,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async {
            ControlMessage::AuthorizeResponse {
                allowed: true,
                reason: None,
                remaining_downloads: None,
            }
        })
    }

    fn on_clipboard_push<'a>(
        &'a self,
        _remote_node_id: String,
        _item: ClipboardItem,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

/// `iroh` ProtocolHandler for `lightning/ctrl/1` ALPN.
#[derive(Debug, Clone)]
pub struct LightningControlProtocol {
    delegate: Arc<dyn ControlDelegate>,
}

impl LightningControlProtocol {
    pub fn new(delegate: Arc<dyn ControlDelegate>) -> Self {
        Self { delegate }
    }
}

const MAX_CONTROL_MSG_BYTES: usize = 16 * 1024 * 1024; // 16 MiB (supports PNG clipboard images)

impl ProtocolHandler for LightningControlProtocol {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote_id = connection.remote_id().to_string();
        debug!(remote = %remote_id, "accepted lightning control connection");

        let (mut send, mut recv) = connection.accept_bi().await?;
        let raw = recv
            .read_to_end(MAX_CONTROL_MSG_BYTES)
            .await
            .map_err(AcceptError::from_err)?;
        let msg: ControlMessage = serde_json::from_slice(&raw).map_err(AcceptError::from_err)?;

        let reply = match msg {
            ControlMessage::AuthorizeShare { share_id, password } => {
                self.delegate
                    .on_authorize_share(remote_id, share_id, password)
                    .await
            }
            ControlMessage::ClipboardPush(item) => {
                let item_id = item.id;
                let ok = self.delegate.on_clipboard_push(remote_id, item).await;
                if ok {
                    ControlMessage::ClipboardAck { item_id }
                } else {
                    warn!("rejected clipboard push from untrusted or disabled peer");
                    ControlMessage::AuthorizeResponse {
                        allowed: false,
                        reason: Some("clipboard sync refused".into()),
                        remaining_downloads: None,
                    }
                }
            }
            ControlMessage::OfferShare { ticket_uri } => {
                self.delegate.on_share_offer(remote_id, ticket_uri).await
            }
            ControlMessage::Ping { ts_ms } => ControlMessage::Pong { ts_ms },
            other => {
                warn!(?other, "unexpected control message on server side");
                ControlMessage::AuthorizeResponse {
                    allowed: false,
                    reason: Some("unexpected message".into()),
                    remaining_downloads: None,
                }
            }
        };

        let reply_bytes = serde_json::to_vec(&reply).map_err(AcceptError::from_err)?;
        send.write_all(&reply_bytes)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish().map_err(AcceptError::from_err)?;
        connection.closed().await;
        Ok(())
    }
}

/// Send a single request-response control message to a remote Lightning peer.
pub async fn send_control_request(
    endpoint: &Endpoint,
    target: EndpointAddr,
    msg: &ControlMessage,
) -> anyhow::Result<ControlMessage> {
    let conn = endpoint.connect(target, CONTROL_ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    let payload = serde_json::to_vec(msg)?;
    send.write_all(&payload).await?;
    send.finish()?;

    let reply_raw = recv.read_to_end(MAX_CONTROL_MSG_BYTES).await?;
    let reply: ControlMessage = serde_json::from_slice(&reply_raw)?;
    conn.close(0u32.into(), b"done");
    Ok(reply)
}

/// Round-trip a `Ping` to a peer and report which path the connection took (LAN / direct / relay).
pub async fn ping_peer(
    endpoint: &Endpoint,
    target: EndpointAddr,
) -> anyhow::Result<(ChannelKind, Option<u32>)> {
    let conn = endpoint.connect(target, CONTROL_ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default();
    send.write_all(&serde_json::to_vec(&ControlMessage::Ping { ts_ms })?)
        .await?;
    send.finish()?;
    let reply_raw = recv.read_to_end(MAX_CONTROL_MSG_BYTES).await?;
    let reply: ControlMessage = serde_json::from_slice(&reply_raw)?;
    let classified = classify_connection(&conn);
    conn.close(0u32.into(), b"done");
    match reply {
        ControlMessage::Pong { ts_ms: echoed } if echoed == ts_ms => Ok(classified),
        other => anyhow::bail!("unexpected ping reply: {other:?}"),
    }
}
