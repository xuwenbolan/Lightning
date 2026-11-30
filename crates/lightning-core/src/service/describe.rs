//! "What is this link?" before anything is downloaded: the name, size and sender for a
//! "Receive <name> from <sender>?" sheet. A v3 link carries none of that, so the sender is
//! asked (`DescribeShare`), which counts no download, grants no lease and wants no password.

use super::LightningService;
use crate::error::{AppError, ErrorCode};
use lightning_net::{ControlError, NetError, ShareSource};
use lightning_proto::{
    refusal, ControlMessage, LightningTicket, LinkDescription, LinkKind, PeerInfo,
};

impl LightningService {
    /// Describe the first share link in `text` (as [`receive_ticket`](Self::receive_ticket)
    /// finds it). Asks the sender of a P2P link; an OpenList link describes itself.
    ///
    /// Errors: `invalid_ticket` / `unsupported_ticket` for text without a usable link;
    /// `share_not_found`, `share_expired`, `share_revoked`, `download_limit_reached` when
    /// the sender says the link cannot be downloaded; `peer_unreachable` / `timeout` when it
    /// cannot be asked. A sender on 0.1.0 does not know the question: then the answer is
    /// what the link itself says (`from_link_only`).
    pub async fn describe_link(&self, text: &str) -> anyhow::Result<LinkDescription> {
        // A `TicketError` is classified as `invalid_ticket` / `unsupported_ticket`.
        let ticket = LightningTicket::find_in_text(text)?;
        let share_id = ticket.share_id();
        let mut described = from_link(&ticket);
        if described.kind == LinkKind::Cloud {
            described.own = self.state.db.get_share(share_id)?.is_some();
            return Ok(described);
        }
        let (_, source) = ShareSource::from_ticket(&ticket)
            .map_err(|err| AppError::new(ErrorCode::InvalidTicket, err.to_string()))?;
        if source.node_id() == self.node_id() {
            // One of ours: the user may see everything about it, whatever state it is in.
            let share = self.state.db.get_share(share_id)?.ok_or_else(|| {
                AppError::new(ErrorCode::ShareNotFound, "this device has no such share")
            })?;
            described.own = true;
            described.sender = self.state.own_peer_info();
            described.requires_password = share.policy.requires_password();
            described.name = Some(share.name);
            described.total_bytes = Some(share.total_bytes);
            described.file_count = Some(share.file_count);
            described.expires_at = share.policy.expires_at;
            return Ok(described);
        }
        let reply = match self.p2p.describe_share(share_id, &source).await {
            Ok(reply) => reply,
            // 0.1.0 cannot read the question and drops the connection unanswered.
            Err(NetError::Other(err)) if is_unanswered(&err) => {
                described.from_link_only = true;
                return Ok(described);
            }
            Err(err) => return Err(err.into()),
        };
        match reply {
            ControlMessage::ShareDescription {
                code: Some(code), ..
            } => Err(refused(&code).into()),
            ControlMessage::ShareDescription {
                code: None,
                sender,
                requires_password,
                name,
                total_bytes,
                file_count,
                expires_at,
            } => {
                described.sender = sender.and_then(PeerInfo::sanitized);
                described.requires_password = requires_password;
                // What the sender says now wins over what an old link said.
                described.name = name
                    .map(|name| lightning_storage::safe_path::sanitize_leaf_name(&name))
                    .or(described.name);
                described.total_bytes = total_bytes.or(described.total_bytes);
                described.file_count = file_count;
                described.expires_at = expires_at;
                Ok(described)
            }
            ControlMessage::AuthorizeResponse {
                allowed: false,
                code: Some(code),
                ..
            } if code == refusal::UNSUPPORTED => {
                described.from_link_only = true;
                Ok(described)
            }
            ControlMessage::AuthorizeResponse {
                allowed: false,
                code,
                reason,
                ..
            } => Err(match code {
                Some(code) => refused(&code),
                None => AppError::new(
                    ErrorCode::PeerRefused,
                    reason.unwrap_or_else(|| "the sender refused".into()),
                ),
            }
            .into()),
            other => Err(AppError::new(
                ErrorCode::PeerRefused,
                format!("the sender answered with {}", other.kind()),
            )
            .into()),
        }
    }
}

/// What the link itself says, before anyone is asked.
fn from_link(ticket: &LightningTicket) -> LinkDescription {
    let named = |name: &str| {
        (!name.trim().is_empty()).then(|| lightning_storage::safe_path::sanitize_leaf_name(name))
    };
    let mut described = LinkDescription {
        share_id: ticket.share_id(),
        kind: LinkKind::P2p,
        sender: None,
        own: false,
        requires_password: false,
        name: None,
        total_bytes: None,
        file_count: None,
        expires_at: None,
        from_link_only: false,
    };
    match ticket {
        LightningTicket::P2p {
            name,
            requires_password,
            ..
        } => {
            described.requires_password = *requires_password;
            if !requires_password {
                described.name = named(name);
            }
        }
        LightningTicket::P2pCompact(link) => described.requires_password = link.requires_password,
        LightningTicket::OpenListE2ee {
            file_name,
            total_bytes,
            ..
        }
        | LightningTicket::OpenListDirect {
            file_name,
            total_bytes,
            ..
        }
        | LightningTicket::Cloud {
            file_name,
            total_bytes,
            ..
        } => {
            described.kind = LinkKind::Cloud;
            described.name = named(file_name);
            described.total_bytes = (*total_bytes > 0).then_some(*total_bytes);
        }
    }
    described
}

/// A refusal code from the sender as the error the user sees.
fn refused(code: &str) -> AppError {
    let code = ErrorCode::from_code(code);
    AppError::new(code, format!("the sender says: {}", code.as_str()))
}

/// The peer was there and gave no answer that is one: it closed the stream or the
/// connection, or sent something unreadable. What a version that cannot parse the message
/// (0.1.0) does. A peer that could not be reached or did not answer in time is not this.
fn is_unanswered(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<ControlError>(),
        Some(ControlError::Refused(_) | ControlError::InvalidReply(_))
    )
}
