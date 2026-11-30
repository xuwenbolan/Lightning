use crate::state::CoreState;
use lightning_net::{BoxFuture, ControlDelegate, ShareOffer};
use lightning_proto::{ClipboardItem, ControlMessage, PairKind, PeerInfo};
use std::sync::Arc;
use uuid::Uuid;

/// Answers control-protocol requests from peers. Dispatch only: the logic lives with the
/// feature it belongs to, as `impl CoreState` blocks under `service/`.
pub(crate) struct CoreControlDelegate {
    state: Arc<CoreState>,
}

impl CoreControlDelegate {
    pub(crate) fn new(state: Arc<CoreState>) -> Self {
        Self { state }
    }
}

impl std::fmt::Debug for CoreControlDelegate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreControlDelegate")
            .finish_non_exhaustive()
    }
}

impl ControlDelegate for CoreControlDelegate {
    fn is_trusted_device(&self, remote_node_id: &str) -> bool {
        self.state.is_trusted_node(remote_node_id)
    }

    fn is_blocked(&self, remote_node_id: &str) -> bool {
        self.state.is_blocked_node(remote_node_id)
    }

    fn answers_ping(&self, remote_node_id: &str) -> bool {
        self.state.answers_ping(remote_node_id)
    }

    fn on_authorize_share<'a>(
        &'a self,
        remote_node_id: String,
        share_id: Uuid,
        password: Option<String>,
        requester: Option<PeerInfo>,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async move {
            self.state
                .authorize_share_from(&remote_node_id, share_id, password, requester)
                .await
        })
    }

    fn on_clipboard_push<'a>(
        &'a self,
        remote_node_id: String,
        item: ClipboardItem,
        ephemeral: bool,
        on_lan: bool,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.state
                .accept_peer_clipboard(&remote_node_id, item, ephemeral, on_lan)
        })
    }

    fn on_describe_share<'a>(
        &'a self,
        remote_node_id: String,
        share_id: Uuid,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async move { self.state.describe_share(&remote_node_id, share_id) })
    }

    fn on_share_offer<'a>(
        &'a self,
        remote_node_id: String,
        offer: ShareOffer,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async move { self.state.receive_offer(&remote_node_id, offer) })
    }

    fn on_offer_cancel<'a>(&'a self, remote_node_id: String, offer_id: Uuid) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.state.offer_cancelled_by(&remote_node_id, offer_id) })
    }

    fn on_offer_result<'a>(
        &'a self,
        remote_node_id: String,
        offer_id: Uuid,
        ok: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.state.offer_result_from(&remote_node_id, offer_id, ok) })
    }

    fn on_pair_request<'a>(
        &'a self,
        remote_node_id: String,
        invite_id: Uuid,
        secret: String,
        kind: PairKind,
        peer: Option<PeerInfo>,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async move {
            self.state
                .answer_pair_request(&remote_node_id, invite_id, &secret, kind, peer)
        })
    }
}
