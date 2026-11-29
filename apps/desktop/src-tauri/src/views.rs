//! What the webviews get to see of the config and of shares.
//!
//! A webview needs to know *that* a secret exists, never the secret: the OpenList password is
//! write-only (an empty value on save keeps the stored one), the password hash of a share is
//! replaced by a flag, and the link inside a request someone sent (`IncomingOffer.ticket_uri`)
//! is left out: the webview accepts a request by its id. Everything that leaves for a webview
//! goes through this module.
//!
//! The views are built by editing the serialized form instead of mirroring the core's structs,
//! so a field the core adds later passes through without a change here.

use crate::prefs::DesktopPrefs;
use lightning_core::{AppConfig, AppEvent};
use lightning_proto::ShareRecord;
use lightning_storage::OpenListConfig;
use serde::Serialize;
use serde_json::{json, Value};
use url::Url;

/// `AppConfig` as the frontend sees it: no OpenList password, `openlist.has_password`
/// instead, plus the settings the shell keeps itself (`notifications`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ConfigView(Value);

impl ConfigView {
    pub fn new(config: &AppConfig, prefs: &DesktopPrefs) -> Self {
        let mut view = to_value(config);
        if let Some(openlist) = view.get_mut("openlist").and_then(Value::as_object_mut) {
            openlist.insert("password".into(), json!(""));
            openlist.insert(
                "has_password".into(),
                json!(!config.openlist.password.is_empty()),
            );
        }
        if let Some(root) = view.as_object_mut() {
            root.insert("notifications".into(), to_value(&prefs.notifications));
        }
        Self(view)
    }
}

/// A `ShareRecord` without its password hash.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ShareView(Value);

impl ShareView {
    pub fn new(share: &ShareRecord) -> Self {
        Self(redacted(share))
    }
}

/// Anything else that carries shares or requests (offers, lists of them), as a webview may
/// see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct View(Value);

impl View {
    pub fn new<T: Serialize>(value: &T) -> Self {
        Self(redacted(value))
    }
}

/// A core event as sent to the webviews.
pub fn event_view(event: &AppEvent) -> Value {
    redacted(event)
}

fn redacted<T: Serialize>(value: &T) -> Value {
    let mut view = to_value(value);
    hide_password_hashes(&mut view);
    hide_request_links(&mut view);
    view
}

fn to_value<T: Serialize>(value: &T) -> Value {
    // These are plain data structs with string keys; serializing them cannot fail.
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Replace every `password_hash` by `has_password`, wherever it sits: in a share, in the share
/// inside an event, and in whatever nests a share policy in the future.
fn hide_password_hashes(value: &mut Value) {
    match value {
        Value::Object(map) => {
            // `SharePolicy` leaves the key out when there is no password.
            let hash = map.remove("password_hash");
            let is_policy = hash.is_some() || map.contains_key("burn_after_read");
            if is_policy {
                let has_password = hash.is_some_and(|hash| !hash.is_null());
                map.insert("has_password".into(), json!(has_password));
            }
            map.values_mut().for_each(hide_password_hashes);
        }
        Value::Array(items) => items.iter_mut().for_each(hide_password_hashes),
        _ => {}
    }
}

/// Drop the link from every incoming request (`IncomingOffer`, told apart by `shown_name`):
/// it is the sender's link for this device, which the webview never needs.
fn hide_request_links(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.contains_key("shown_name") {
                map.remove("ticket_uri");
            }
            map.values_mut().for_each(hide_request_links);
        }
        Value::Array(items) => items.iter_mut().for_each(hide_request_links),
        _ => {}
    }
}

/// Everything the OpenList credentials are sent to, in a comparable form.
#[derive(Debug, PartialEq, Eq)]
struct CredentialTargets {
    /// Scheme, host and port of the WebDAV endpoint (Basic auth on every request).
    dav: String,
    /// The same for the site the API login goes to, when it is configured separately.
    api: Option<String>,
    username: String,
    /// The proxy, when it could read the credentials: only for a server without TLS.
    cleartext_proxy: Option<String>,
}

fn server_of(url: &str) -> String {
    let url = url.trim();
    match Url::parse(url) {
        Ok(parsed) if parsed.has_host() => parsed.origin().ascii_serialization(),
        // Not a URL the backend can use either; only an identical string is the same server.
        _ => url.to_string(),
    }
}

fn credential_targets(config: &OpenListConfig) -> CredentialTargets {
    let set = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let dav = server_of(&config.endpoint_url);
    let api = set(&config.public_base_url).map(|url| server_of(&url));
    let encrypted = [Some(&dav), api.as_ref()]
        .into_iter()
        .flatten()
        .all(|server| server.starts_with("https://"));
    CredentialTargets {
        dav,
        api,
        username: config.username.clone(),
        cleartext_proxy: set(&config.proxy_url).filter(|_| !encrypted),
    }
}

/// Fill in the stored OpenList password where the webview sent none.
///
/// The webview never holds the password, so an empty one means "unchanged". That is only
/// honoured while the password would still go where it went before: a webview that could
/// point the saved credentials at another server (or, without TLS, through another proxy)
/// would not need to read them. When the destination changes, the password has to come with
/// it; otherwise it is dropped and the user is asked again.
pub fn keep_stored_password(incoming: &mut OpenListConfig, stored: &OpenListConfig) {
    if incoming.password.is_empty()
        && incoming.is_configured()
        && credential_targets(incoming) == credential_targets(stored)
    {
        incoming.password = stored.password.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lightning_proto::{
        IncomingOffer, IncomingState, OfferSummary, PairKind, ShareControlScope, ShareMode,
        ShareOrigin, SharePolicy, ShareStatus,
    };
    use uuid::Uuid;

    const SECRET: &str = "correct horse battery staple";
    const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNo";

    fn openlist(endpoint: &str, username: &str, password: &str) -> OpenListConfig {
        OpenListConfig {
            endpoint_url: endpoint.into(),
            username: username.into(),
            password: password.into(),
            base_dir: "lightning-drop".into(),
            public_base_url: None,
            proxy_url: None,
            allow_insecure_http: false,
        }
    }

    fn share(password_hash: Option<&str>) -> ShareRecord {
        ShareRecord {
            id: Uuid::new_v4(),
            mode: ShareMode::P2pSeeding,
            control_scope: ShareControlScope::LightningEnforced,
            name: "report.pdf".into(),
            source_paths: vec!["/docs/report.pdf".into()],
            total_bytes: 10,
            file_count: 1,
            policy: SharePolicy {
                expires_at: None,
                max_downloads: Some(3),
                password_hash: password_hash.map(str::to_string),
                burn_after_read: false,
            },
            downloads: 0,
            status: ShareStatus::Active,
            share_uri: "lightning://v2/abc".into(),
            blob_hash: Some("hash".into()),
            remote_path: None,
            encryption: None,
            created_at: Utc::now(),
            origin: ShareOrigin::Link,
            audience_node_id: None,
            skipped_entries: 0,
            openlist: None,
        }
    }

    #[test]
    fn the_config_view_never_contains_the_openlist_password() {
        let mut config = AppConfig {
            openlist: openlist("https://alist.example.com/dav", "mia", SECRET),
            ..Default::default()
        };
        let view =
            serde_json::to_value(ConfigView::new(&config, &DesktopPrefs::default())).unwrap();

        assert!(!view.to_string().contains(SECRET));
        assert_eq!(view["openlist"]["password"], "");
        assert_eq!(view["openlist"]["has_password"], true);
        // Everything else is the config as the frontend already knows it.
        assert_eq!(view["openlist"]["username"], "mia");
        assert_eq!(view["device_id"], config.device_id.to_string());
        assert_eq!(view["notifications"]["transfer_received"], true);

        config.openlist.password.clear();
        let view =
            serde_json::to_value(ConfigView::new(&config, &DesktopPrefs::default())).unwrap();
        assert_eq!(view["openlist"]["has_password"], false);
    }

    #[test]
    fn the_view_reads_back_as_a_config_with_an_empty_password() {
        // The frontend sends the view back to `update_config`; the extra keys are ignored.
        let config = AppConfig {
            openlist: openlist("https://alist.example.com/dav", "mia", SECRET),
            ..Default::default()
        };
        let view =
            serde_json::to_value(ConfigView::new(&config, &DesktopPrefs::default())).unwrap();
        let round_trip: AppConfig = serde_json::from_value(view).unwrap();
        assert_eq!(round_trip.openlist.password, "");
        assert_eq!(round_trip.openlist.username, "mia");
        assert_eq!(round_trip.device_id, config.device_id);
    }

    #[test]
    fn a_share_view_has_a_flag_instead_of_the_hash() {
        let view = serde_json::to_value(ShareView::new(&share(Some(HASH)))).unwrap();
        assert!(!view.to_string().contains("argon2"));
        assert!(view["policy"].get("password_hash").is_none());
        assert_eq!(view["policy"]["has_password"], true);
        assert_eq!(view["policy"]["max_downloads"], 3);
        assert_eq!(view["name"], "report.pdf");

        let open = serde_json::to_value(ShareView::new(&share(None))).unwrap();
        assert_eq!(open["policy"]["has_password"], false);
    }

    #[test]
    fn the_stored_share_keeps_its_hash() {
        // The view is a copy for the webview. The record itself, in the form the database
        // stores it, must keep the hash: the sender checks passwords against the reloaded
        // record, and one without a hash would let everyone in.
        let record = share(Some(HASH));
        let _view = ShareView::new(&record);

        let stored = serde_json::to_string(&record).unwrap();
        let reloaded: ShareRecord = serde_json::from_str(&stored).unwrap();
        assert!(reloaded.policy.requires_password());
        assert_eq!(reloaded.policy.password_hash.as_deref(), Some(HASH));
    }

    #[test]
    fn share_events_are_stripped_and_other_events_are_untouched() {
        let event = AppEvent::ShareUpdated(share(Some(HASH)));
        let view = event_view(&event);
        assert!(!view.to_string().contains("argon2"));
        assert_eq!(view["event"], "share_updated");
        assert_eq!(view["policy"]["has_password"], true);

        let event = AppEvent::UpdateReady {
            version: "1.2.3".into(),
        };
        assert_eq!(event_view(&event), serde_json::to_value(&event).unwrap());
    }

    #[test]
    fn a_hash_is_removed_at_any_depth() {
        let mut nested = json!({
            "items": [{ "share": { "policy": { "password_hash": HASH, "burn_after_read": false } } }]
        });
        hide_password_hashes(&mut nested);
        assert!(!nested.to_string().contains("argon2"));
        assert_eq!(nested["items"][0]["share"]["policy"]["has_password"], true);
    }

    #[test]
    fn a_request_reaches_the_webview_without_its_link() {
        let now = Utc::now();
        let offer = IncomingOffer {
            id: Uuid::new_v4(),
            remote_offer_id: None,
            node_id: "node".into(),
            peer_kind: PairKind::Device,
            peer_id: Uuid::new_v4(),
            shown_name: "Mia's Mac".into(),
            not_in_people: false,
            name_conflict: false,
            share_id: Uuid::new_v4(),
            ticket_uri: "lightning://v2/secret-ticket".into(),
            summary: OfferSummary::default(),
            auto_accepted: false,
            state: IncomingState::Pending,
            ignored_at: None,
            error_code: None,
            local_path: None,
            created_at: now,
            updated_at: now,
            expires_at: now,
        };
        let view = serde_json::to_value(View::new(&vec![offer.clone()])).unwrap();
        assert!(!view.to_string().contains("secret-ticket"));
        assert_eq!(view[0]["shown_name"], "Mia's Mac");

        let event = AppEvent::OffersUpdated {
            incoming: vec![offer],
            outgoing: vec![],
        };
        let view = event_view(&event);
        assert!(!view.to_string().contains("secret-ticket"));
        assert_eq!(view["incoming"][0]["state"], "pending");
    }

    fn kept(incoming: &OpenListConfig, stored: &OpenListConfig) -> bool {
        let mut incoming = incoming.clone();
        keep_stored_password(&mut incoming, stored);
        incoming.password == stored.password
    }

    #[test]
    fn an_empty_password_keeps_the_stored_one_for_the_same_server() {
        let stored = openlist("https://alist.example.com/dav", "mia", SECRET);
        let mut incoming = openlist("https://alist.example.com/dav", "mia", "");
        assert!(kept(&incoming, &stored));

        // Another path on the same server, another folder: same place for the credentials.
        incoming.endpoint_url = "https://alist.example.com/dav/".into();
        incoming.base_dir = "drop".into();
        assert!(kept(&incoming, &stored));
    }

    #[test]
    fn a_new_password_replaces_the_stored_one() {
        let stored = openlist("https://alist.example.com/dav", "mia", SECRET);
        let mut incoming = openlist("https://alist.example.com/dav", "mia", "new password");
        keep_stored_password(&mut incoming, &stored);
        assert_eq!(incoming.password, "new password");
    }

    #[test]
    fn the_stored_password_is_not_sent_to_another_server_or_user() {
        let stored = openlist("https://alist.example.com/dav", "mia", SECRET);
        let elsewhere = [
            openlist("https://evil.example.net/dav", "mia", ""),
            // Same host without TLS, or on another port, is another server.
            openlist("http://alist.example.com/dav", "mia", ""),
            openlist("https://alist.example.com:8443/dav", "mia", ""),
            openlist("https://alist.example.com/dav", "someone-else", ""),
            // Cleared: nothing is configured, so nothing is kept.
            openlist("", "mia", ""),
        ];
        for incoming in &elsewhere {
            assert!(!kept(incoming, &stored), "{}", incoming.endpoint_url);
        }
    }

    #[test]
    fn the_api_site_counts_as_a_destination() {
        // The login request (user name + password) goes to this site, not to the DAV endpoint.
        let stored = openlist("https://alist.example.com/dav", "mia", SECRET);
        let mut incoming = openlist("https://alist.example.com/dav", "mia", "");
        incoming.public_base_url = Some("https://evil.example.net".into());
        assert!(!kept(&incoming, &stored));

        let mut stored = stored;
        stored.public_base_url = Some("https://cdn.example.com/alist".into());
        let mut incoming = openlist("https://alist.example.com/dav", "mia", "");
        incoming.public_base_url = Some("https://cdn.example.com/alist/d/".into());
        assert!(kept(&incoming, &stored));
    }

    #[test]
    fn a_proxy_only_matters_when_it_could_read_the_credentials() {
        let stored = openlist("https://alist.example.com/dav", "mia", SECRET);
        let mut incoming = openlist("https://alist.example.com/dav", "mia", "");
        incoming.proxy_url = Some("http://127.0.0.1:7890".into());
        // TLS end to end: the proxy sees a tunnel.
        assert!(kept(&incoming, &stored));

        let stored = openlist("http://nas.local:5244/dav", "mia", SECRET);
        let mut incoming = openlist("http://nas.local:5244/dav", "mia", "");
        assert!(kept(&incoming, &stored));
        incoming.proxy_url = Some("http://evil.example.net:8080".into());
        assert!(!kept(&incoming, &stored));
    }
}
