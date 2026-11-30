//! The `network.*` settings about relays and transfer speed, and what the node makes of them.

use super::{ConfigIssue, NetworkConfig};
use lightning_net::{CongestionControl, ParallelFetch, RelayChoice, RelaySpec, TransportTuning};
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

/// One relay of `network.relays`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayEntry {
    /// `https://relay.example.com`.
    pub url: String,
    /// Sent as a bearer token to this relay, for relays that admit only their users. Kept in
    /// the secret store (`lightning/relay/<host>:<port>`), never in config.toml and never
    /// sent to the frontend: it is only ever read from a file (a token written there by hand
    /// is moved into the secret store at the next start) and filled in at startup from the
    /// secret store. See `service/relay_tokens.rs`.
    #[serde(default, skip_serializing)]
    pub auth_token: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuicWindows {
    #[default]
    LongRange,
    Standard,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CongestionSetting {
    #[default]
    Cubic,
    Bbr3,
}

pub const PARALLEL_STREAMS_RANGE: RangeInclusive<u8> = 1..=16;
pub(super) const DEFAULT_PARALLEL_STREAMS: u8 = 4;

/// At most this many entries in `network.relays`: the node probes every relay it knows.
const MAX_RELAYS: usize = 16;

impl NetworkConfig {
    /// The QUIC settings the node starts with.
    pub fn transport_tuning(&self) -> TransportTuning {
        let windows = match self.quic_windows {
            QuicWindows::LongRange => TransportTuning::long_range(),
            QuicWindows::Standard => TransportTuning::standard(),
        };
        windows.with_congestion(match self.congestion_control {
            CongestionSetting::Cubic => CongestionControl::Cubic,
            CongestionSetting::Bbr3 => CongestionControl::Bbr3,
        })
    }

    /// How downloads fetch large files.
    pub fn parallel_fetch(&self) -> ParallelFetch {
        let streams = self.parallel_streams.clamp(
            *PARALLEL_STREAMS_RANGE.start(),
            *PARALLEL_STREAMS_RANGE.end(),
        );
        ParallelFetch {
            streams: usize::from(streams),
            ..ParallelFetch::default()
        }
    }

    /// The relays the node uses, from `custom_relay_url` (alone, as it always was) or from
    /// `relays` and `default_relays`. Entries that cannot work are left out; `Err` carries the
    /// usable choice and says that something was left out, for a startup notice.
    pub fn relay_choice(&self) -> Result<RelayChoice, RelayChoice> {
        match self.relay_url() {
            Ok(Some(url)) => {
                return Ok(RelayChoice::Custom {
                    relays: vec![RelaySpec::new(url)],
                    with_defaults: false,
                })
            }
            Ok(None) => {}
            // The single relay is unusable: carry on with the list, and report it.
            Err(_) => return Err(self.relay_list().0),
        }
        let (choice, dropped) = self.relay_list();
        if dropped {
            Err(choice)
        } else {
            Ok(choice)
        }
    }

    fn relay_list(&self) -> (RelayChoice, bool) {
        let mut dropped = self.relays.len() > MAX_RELAYS;
        let relays: Vec<RelaySpec> = self
            .relays
            .iter()
            .take(MAX_RELAYS)
            .filter(|entry| {
                let usable = relay_url_usable(&entry.url);
                dropped |= !usable;
                usable
            })
            .map(|entry| RelaySpec {
                url: entry.url.trim().to_owned(),
                auth_token: entry
                    .auth_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(String::from),
            })
            .collect();
        let choice = if relays.is_empty() {
            RelayChoice::Default
        } else {
            RelayChoice::Custom {
                relays,
                with_defaults: self.default_relays,
            }
        };
        (choice, dropped)
    }

    /// The first `network.*` speed or relay setting that cannot work.
    pub(super) fn speed_issue(&self) -> Option<ConfigIssue> {
        if !PARALLEL_STREAMS_RANGE.contains(&self.parallel_streams) {
            return Some(ConfigIssue::new(
                "network.parallel_streams",
                format!(
                    "a large file is fetched over {} to {} streams",
                    PARALLEL_STREAMS_RANGE.start(),
                    PARALLEL_STREAMS_RANGE.end()
                ),
            ));
        }
        if self.relays.len() > MAX_RELAYS {
            return Some(ConfigIssue::new(
                "network.relays",
                format!("at most {MAX_RELAYS} relays"),
            ));
        }
        self.relays
            .iter()
            .any(|entry| !relay_url_usable(&entry.url))
            .then(|| {
                ConfigIssue::new(
                    "network.relays",
                    "every relay must be an http(s) URL such as https://relay.example.com",
                )
            })
    }
}

/// The same test as for `custom_relay_url`, and what iroh itself accepts.
fn relay_url_usable(raw: &str) -> bool {
    let raw = raw.trim();
    reqwest::Url::parse(raw).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|h| !h.is_empty())
    }) && raw.parse::<lightning_net::RelayUrl>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_n0s_relays_long_windows_cubic_and_four_streams() {
        let cfg = NetworkConfig::default();
        assert_eq!(cfg.relay_choice(), Ok(RelayChoice::Default));
        assert_eq!(cfg.transport_tuning(), TransportTuning::long_range());
        assert_eq!(cfg.parallel_fetch().streams, 4);
        // A file from before these settings existed loads with them.
        let old: NetworkConfig = toml::from_str("lan_discovery = false").unwrap();
        assert_eq!(old.quic_windows, QuicWindows::LongRange);
        assert_eq!(old.congestion_control, CongestionSetting::Cubic);
        assert!(old.default_relays && old.relays.is_empty());
    }

    #[test]
    fn settings_reach_the_node() {
        let cfg: NetworkConfig = toml::from_str(
            r#"
            quic_windows = "standard"
            congestion_control = "bbr3"
            parallel_streams = 1
            default_relays = false
            [[relays]]
            url = "https://relay-a.example.com"
            [[relays]]
            url = " https://relay-b.example.com "
            auth_token = "pass"
            "#,
        )
        .unwrap();
        assert_eq!(
            cfg.transport_tuning(),
            TransportTuning::standard().with_congestion(CongestionControl::Bbr3)
        );
        assert_eq!(cfg.parallel_fetch().streams, 1);
        assert_eq!(
            cfg.relay_choice(),
            Ok(RelayChoice::Custom {
                relays: vec![
                    RelaySpec::new("https://relay-a.example.com"),
                    RelaySpec {
                        url: "https://relay-b.example.com".into(),
                        auth_token: Some("pass".into()),
                    },
                ],
                with_defaults: false,
            })
        );
        assert!(cfg.speed_issue().is_none());
        // What the frontend sends and reads back.
        let json = serde_json::to_value(&cfg).unwrap();
        assert_eq!(json["congestion_control"], "bbr3");
        assert_eq!(json["quic_windows"], "standard");
        assert_eq!(
            json["relays"][0],
            serde_json::json!({"url": "https://relay-a.example.com"})
        );
    }

    #[test]
    fn the_single_custom_relay_keeps_its_meaning() {
        let cfg = NetworkConfig {
            custom_relay_url: Some("https://mine.example.com".into()),
            relays: vec![RelayEntry {
                url: "https://other.example.com".into(),
                auth_token: None,
            }],
            ..NetworkConfig::default()
        };
        assert_eq!(
            cfg.relay_choice(),
            Ok(RelayChoice::Custom {
                relays: vec![RelaySpec::new("https://mine.example.com")],
                with_defaults: false,
            })
        );
    }

    #[test]
    fn unusable_relays_are_left_out_and_reported() {
        let entry = |url: &str| RelayEntry {
            url: url.into(),
            auth_token: None,
        };
        let cfg = NetworkConfig {
            relays: vec![entry("relay.example.com"), entry("https://ok.example.com")],
            ..NetworkConfig::default()
        };
        assert_eq!(
            cfg.relay_choice(),
            Err(RelayChoice::Custom {
                relays: vec![RelaySpec::new("https://ok.example.com")],
                with_defaults: true,
            })
        );
        assert_eq!(cfg.speed_issue().unwrap().field, "network.relays");
        // Only broken ones: the defaults, reported.
        let cfg = NetworkConfig {
            relays: vec![entry("nope")],
            ..NetworkConfig::default()
        };
        assert_eq!(cfg.relay_choice(), Err(RelayChoice::Default));
        // A broken single relay does not take the list down with it.
        let cfg = NetworkConfig {
            custom_relay_url: Some("relay.example.com".into()),
            relays: vec![entry("https://ok.example.com")],
            ..NetworkConfig::default()
        };
        assert!(matches!(
            cfg.relay_choice(),
            Err(RelayChoice::Custom { .. })
        ));

        let cfg = NetworkConfig {
            parallel_streams: 0,
            ..NetworkConfig::default()
        };
        assert_eq!(cfg.speed_issue().unwrap().field, "network.parallel_streams");
        assert_eq!(cfg.parallel_fetch().streams, 1, "used clamped anyway");
    }
}
