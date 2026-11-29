//! `GET` and `POST /api/v1/clipboard`.

use crate::auth::Authed;
use crate::http::ApiError;
use crate::server::AppState;
use crate::signed;
use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use chrono::Utc;
use futures::StreamExt;
use lightning_proto::{ClipboardItem, ClipboardKind, TrustedDevice};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Longest text a phone may put on the desktop's clipboard, the same bound trusted desktops
/// have between each other.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;
/// Largest clipboard request body: an image of a few megabytes as base64 inside JSON, plus
/// the sealing overhead on the signed channel. Bodies are read only after authentication.
pub const MAX_CLIPBOARD_BODY_BYTES: usize = 8 * 1024 * 1024;

/// On a raw clipboard response without content: what kind of item the clipboard holds, when
/// it is not text.
const CLIPBOARD_KIND_HEADER: &str = "x-lightning-clipboard-kind";
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug, Deserialize)]
pub(crate) struct ClipboardQuery {
    format: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClipboardJsonRequest {
    text: Option<String>,
    image_b64: Option<String>,
}

/// What a push is answered with. Deliberately not the item itself: the phone knows what it
/// sent, and echoing it would put the text on the wire a second time.
#[derive(Debug, Serialize)]
struct ClipboardReceipt {
    id: Uuid,
    content_hash: String,
}

pub(crate) async fn get_clipboard(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    Query(query): Query<ClipboardQuery>,
) -> Result<Response, ApiError> {
    if !authed.device.sync_clipboard {
        return Err(ApiError::CLIPBOARD_SYNC_OFF);
    }
    let Some(item) = state.delegate.get_latest_clipboard().await else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    if query.format.as_deref() != Some("raw") {
        return Ok(Json(item).into_response());
    }
    match item.text {
        Some(text) if item.kind == ClipboardKind::Text => {
            Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
        }
        // An image or a file has no raw text form. An empty 200 would read as "the clipboard
        // holds an empty string" and make the client paste nothing over what it had.
        _ => Ok((
            StatusCode::NO_CONTENT,
            [(
                HeaderName::from_static(CLIPBOARD_KIND_HEADER),
                kind_name(item.kind),
            )],
        )
            .into_response()),
    }
}

fn kind_name(kind: ClipboardKind) -> &'static str {
    match kind {
        ClipboardKind::Text => "text",
        ClipboardKind::ImagePng => "image_png",
        ClipboardKind::FileRef => "file_ref",
    }
}

pub(crate) async fn post_clipboard(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    // Everything that can refuse the request without its body comes first.
    if !authed.device.sync_clipboard {
        return Err(ApiError::CLIPBOARD_SYNC_OFF);
    }
    let declared_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared_length.is_some_and(|len| len > MAX_CLIPBOARD_BODY_BYTES as u64) {
        return Err(ApiError::TOO_LARGE);
    }

    let read = read_bounded(body, MAX_CLIPBOARD_BODY_BYTES);
    let body = tokio::time::timeout(state.limits.body_read_timeout, read)
        .await
        .map_err(|_| ApiError::TIMEOUT)??;

    let (body, content_type) = match authed.signed() {
        Some(session) => {
            if !session.body_is_sealed {
                return Err(ApiError::BODY_NOT_SEALED);
            }
            if signed::body_hash(&body) != session.declared_body_hash {
                return Err(ApiError::BODY_MISMATCH);
            }
            let plain = signed::open(session.keys.request_body_key(), &body)
                .await
                .map_err(|_| ApiError::BODY_MISMATCH)?;
            let inner_type = session.inner_type.clone().unwrap_or_default();
            (Bytes::from(plain), inner_type)
        }
        None => {
            let content_type = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("text/plain")
                .to_owned();
            (body, content_type)
        }
    };

    let item = if content_type.starts_with("application/json") {
        let request: ClipboardJsonRequest =
            serde_json::from_slice(&body).map_err(|_| ApiError::BAD_REQUEST)?;
        match (request.image_b64, request.text) {
            (Some(image), _) => image_item(&authed.device, &image)?,
            (None, Some(text)) => text_item(&authed.device, text)?,
            (None, None) => return Err(ApiError::BAD_REQUEST),
        }
    } else {
        let text = String::from_utf8(body.to_vec()).map_err(|_| ApiError::BAD_REQUEST)?;
        text_item(&authed.device, text)?
    };

    let receipt = ClipboardReceipt {
        id: item.id,
        content_hash: item.content_hash.clone(),
    };
    state
        .delegate
        .on_incoming_clipboard(&authed.device, item)
        .await
        .map_err(|_| ApiError::INTERNAL)?;
    Ok(Json(receipt).into_response())
}

/// The whole body, unless it is longer than `limit` (a chunked body declares no length up
/// front). Stops reading at the limit instead of buffering what will be refused anyway.
pub(crate) async fn read_bounded(body: Body, limit: usize) -> Result<Bytes, ApiError> {
    let mut chunks = body.into_data_stream();
    let mut buffer = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| ApiError::BAD_REQUEST)?;
        if buffer.len() + chunk.len() > limit {
            return Err(ApiError::TOO_LARGE);
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buffer))
}

fn text_item(device: &TrustedDevice, text: String) -> Result<ClipboardItem, ApiError> {
    if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return Err(ApiError::TOO_LARGE);
    }
    if text.trim().is_empty() {
        return Err(ApiError::BAD_REQUEST);
    }
    Ok(new_item(
        device,
        ClipboardKind::Text,
        lightning_crypto::blake3_hex(text.as_bytes()),
        text.len(),
        Some(text),
        None,
    ))
}

/// An image arrives as base64 in JSON. It is stored and shown as given, so it has to be
/// what it claims: valid base64 of a PNG.
fn image_item(device: &TrustedDevice, image_b64: &str) -> Result<ClipboardItem, ApiError> {
    // iOS Shortcuts wraps base64 at 76 columns by default.
    let compact: String = image_b64
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let png = STANDARD
        .decode(compact.as_bytes())
        .map_err(|_| ApiError::BAD_REQUEST)?;
    if !png.starts_with(PNG_MAGIC) {
        return Err(ApiError::UNSUPPORTED_TYPE);
    }
    Ok(new_item(
        device,
        ClipboardKind::ImagePng,
        lightning_crypto::blake3_hex(&png),
        png.len(),
        None,
        Some(compact),
    ))
}

fn new_item(
    device: &TrustedDevice,
    kind: ClipboardKind,
    content_hash: String,
    size: usize,
    text: Option<String>,
    image_b64: Option<String>,
) -> ClipboardItem {
    ClipboardItem {
        id: Uuid::new_v4(),
        kind,
        content_hash,
        text,
        image_b64,
        file_name: None,
        size_bytes: size as u64,
        source_device_id: device.id.to_string(),
        source_device_name: device.name.clone(),
        pinned: false,
        created_at: Utc::now(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_proto::DevicePlatform;

    fn phone() -> TrustedDevice {
        TrustedDevice {
            id: Uuid::new_v4(),
            name: "Phone".into(),
            platform: DevicePlatform::Android,
            iroh_node_id: None,
            bridge_token_hash: None,
            bridge_key_hex: None,
            auto_accept_files: true,
            sync_clipboard: true,
            last_seen_at: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn text_is_bounded_and_blank_text_is_refused() {
        let ok = text_item(&phone(), "a".repeat(MAX_CLIPBOARD_TEXT_BYTES)).unwrap();
        assert_eq!(ok.size_bytes, MAX_CLIPBOARD_TEXT_BYTES as u64);
        assert_eq!(
            text_item(&phone(), "a".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1)).unwrap_err(),
            ApiError::TOO_LARGE
        );
        assert_eq!(
            text_item(&phone(), " \n ".into()).unwrap_err(),
            ApiError::BAD_REQUEST
        );
    }

    #[test]
    fn an_image_must_be_base64_of_a_png() {
        let mut png = PNG_MAGIC.to_vec();
        png.extend_from_slice(b"rest of the image");
        let encoded = STANDARD.encode(&png);
        // Wrapped the way iOS Shortcuts wraps it.
        let wrapped = format!("{}\r\n{}", &encoded[..8], &encoded[8..]);

        let item = image_item(&phone(), &wrapped).unwrap();
        assert_eq!(item.kind, ClipboardKind::ImagePng);
        assert_eq!(item.image_b64.as_deref(), Some(encoded.as_str()));
        assert_eq!(item.size_bytes, png.len() as u64);
        assert_eq!(item.content_hash, lightning_crypto::blake3_hex(&png));

        assert_eq!(
            image_item(&phone(), "not base64 !!").unwrap_err(),
            ApiError::BAD_REQUEST
        );
        assert_eq!(
            image_item(&phone(), &STANDARD.encode(b"<script>alert(1)</script>")).unwrap_err(),
            ApiError::UNSUPPORTED_TYPE
        );
    }
}
