//! How the node's QUIC connections are tuned for long paths, and which relays it uses.
//!
//! QUIC flow control caps every stream at `stream_receive_window / RTT` and every connection
//! at `send_window / RTT`, whatever the bandwidth. noq's defaults are sized for 100 Mbit/s at
//! 100 ms (1.25 MB per stream, 10 MB in flight): between China and Europe (about 250 ms) that
//! is 5 MB/s per stream however fast both ends are. [`TransportTuning::long_range`], the
//! default, raises the windows so that the window stops being the limit, and lets the
//! congestion controller be chosen.
//!
//! The windows are credit, not buffers: memory is only used for data that has arrived and not
//! been read yet (receive) or has been sent and not yet acknowledged (send). The worst case
//! is bounded per connection by [`TransportTuning::receive_window`] and
//! [`TransportTuning::send_window`].

use iroh::endpoint::{QuicTransportConfig, VarInt};
use iroh::{RelayConfig, RelayMap, RelayMode, RelayUrl};
use std::sync::Arc;

/// The congestion controllers the locked noq offers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CongestionControl {
    /// noq's default, and the safe choice: loss-based like TCP's.
    #[default]
    Cubic,
    /// BBRv3: model-based, much less sensitive to random loss, which is what dominates on
    /// long international paths. Off by default until benchmarks on the real routes say so.
    Bbr3,
}

/// QUIC parameters of the node's endpoint. They apply to every connection it makes and
/// accepts. Flow control is enforced by the receiving side, so a download speeds up once the
/// receiver runs with large windows, and the sender's `send_window` lets it use them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportTuning {
    /// Bytes a peer may send on one stream before it waits for this side to read.
    pub stream_receive_window: u32,
    /// Bytes a peer may send on all streams of a connection together.
    pub receive_window: u32,
    /// Bytes this side keeps in flight (sent, not yet acknowledged) on one connection.
    pub send_window: u64,
    pub congestion: CongestionControl,
}

/// One stream at 16 MiB keeps about 64 MB/s going over a 250 ms path.
pub const LONG_RANGE_STREAM_WINDOW: u32 = 16 * 1024 * 1024;
/// Room for four such streams at once (a parallel download), and a bound on what one
/// connection can make this side buffer.
pub const LONG_RANGE_RECEIVE_WINDOW: u32 = 64 * 1024 * 1024;
/// Matches the receive side: with less in flight, `send_window / RTT` would be the limit.
pub const LONG_RANGE_SEND_WINDOW: u64 = 64 * 1024 * 1024;

impl TransportTuning {
    /// Windows for paths up to about 250 ms at up to about 64 MB/s per stream.
    pub const fn long_range() -> Self {
        Self {
            stream_receive_window: LONG_RANGE_STREAM_WINDOW,
            receive_window: LONG_RANGE_RECEIVE_WINDOW,
            send_window: LONG_RANGE_SEND_WINDOW,
            congestion: CongestionControl::Cubic,
        }
    }

    /// noq's own defaults (1.25 MB per stream, 10 MB in flight), for comparison in
    /// benchmarks and as the conservative choice in the settings.
    pub const fn standard() -> Self {
        Self {
            stream_receive_window: 1_250_000,
            // noq leaves the connection-wide window unbounded; the streams bound it.
            receive_window: u32::MAX,
            send_window: 10_000_000,
            congestion: CongestionControl::Cubic,
        }
    }

    pub const fn with_congestion(mut self, congestion: CongestionControl) -> Self {
        self.congestion = congestion;
        self
    }

    /// The endpoint's transport config: iroh's own settings (keep-alives, multipath, NAT
    /// traversal), with these windows and this controller.
    pub fn quic_config(&self) -> QuicTransportConfig {
        let builder = QuicTransportConfig::builder()
            .stream_receive_window(VarInt::from_u32(self.stream_receive_window))
            .receive_window(VarInt::from_u32(self.receive_window))
            .send_window(self.send_window);
        match self.congestion {
            CongestionControl::Cubic => builder,
            CongestionControl::Bbr3 => builder.congestion_controller_factory(Arc::new(
                noq_proto::congestion::Bbr3Config::default(),
            )),
        }
        .build()
    }
}

impl Default for TransportTuning {
    fn default() -> Self {
        Self::long_range()
    }
}

/// A relay server the node may use, with the token it needs if it asks for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaySpec {
    pub url: String,
    /// Sent as `Authorization: Bearer <token>` when connecting to this relay.
    pub auth_token: Option<String>,
}

impl RelaySpec {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            auth_token: None,
        }
    }
}

/// Which relays the node uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RelayChoice {
    /// n0's public relays.
    #[default]
    Default,
    /// These relays, plus n0's when `with_defaults`. The node picks its home relay among
    /// all of them by latency; a peer's relay is reached whether or not it is in the list,
    /// but only a relay in the list gets its token.
    Custom {
        relays: Vec<RelaySpec>,
        with_defaults: bool,
    },
}

/// Why a relay list cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid relay url {url:?}: {reason}")]
pub struct InvalidRelay {
    pub url: String,
    pub reason: String,
}

impl RelayChoice {
    /// The iroh relay mode for this choice. An empty custom list without the defaults would
    /// leave the node without any relay; that is the same as the defaults here, since turning
    /// relays off is not something a setting may do by accident.
    pub fn relay_mode(&self) -> Result<RelayMode, InvalidRelay> {
        let RelayChoice::Custom {
            relays,
            with_defaults,
        } = self
        else {
            return Ok(RelayMode::Default);
        };
        if relays.is_empty() {
            return Ok(RelayMode::Default);
        }
        let map = if *with_defaults {
            RelayMode::Default.relay_map()
        } else {
            RelayMap::empty()
        };
        for spec in relays {
            let url: RelayUrl = spec.url.trim().parse().map_err(|err| InvalidRelay {
                url: spec.url.clone(),
                reason: format!("{err}"),
            })?;
            let mut config = RelayConfig::from(url.clone());
            if let Some(token) = spec.auth_token.as_deref().filter(|t| !t.is_empty()) {
                config = config.with_auth_token(token);
            }
            map.insert(url, Arc::new(config));
        }
        Ok(RelayMode::Custom(map))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The config is opaque; its debug form is the one place its values can be read back.
    fn shown(tuning: TransportTuning) -> String {
        format!("{:?}", tuning.quic_config())
    }

    #[test]
    fn the_windows_reach_the_quic_config() {
        let long = shown(TransportTuning::long_range());
        assert!(long.contains("stream_receive_window: 16777216"), "{long}");
        assert!(long.contains("receive_window: 67108864"), "{long}");
        assert!(long.contains("send_window: 67108864"), "{long}");
        let standard = shown(TransportTuning::standard());
        assert!(
            standard.contains("stream_receive_window: 1250000"),
            "{standard}"
        );
        assert!(standard.contains("send_window: 10000000"), "{standard}");
        assert_eq!(TransportTuning::default(), TransportTuning::long_range());
        assert_eq!(
            TransportTuning::default().congestion,
            CongestionControl::Cubic,
            "BBR is opt-in"
        );
    }

    #[test]
    fn the_long_range_windows_lift_the_cap_on_a_250_ms_path() {
        let per_stream = |window: u32| f64::from(window) / 0.25 / 1e6;
        assert!(per_stream(TransportTuning::standard().stream_receive_window) < 5.1);
        assert!(per_stream(TransportTuning::long_range().stream_receive_window) > 64.0);
        let in_flight = TransportTuning::long_range().send_window as f64 / 0.25 / 1e6;
        assert!(in_flight > 250.0);
    }

    #[test]
    fn relay_choices_become_relay_maps() {
        assert!(matches!(
            RelayChoice::Default.relay_mode().unwrap(),
            RelayMode::Default
        ));
        // Nothing listed is the defaults, never "no relay at all".
        let empty = RelayChoice::Custom {
            relays: vec![],
            with_defaults: false,
        };
        assert!(matches!(empty.relay_mode().unwrap(), RelayMode::Default));

        let own = RelayChoice::Custom {
            relays: vec![
                RelaySpec::new("https://relay-a.example.com"),
                RelaySpec {
                    url: " https://relay-b.example.com ".into(),
                    auth_token: Some("pass".into()),
                },
            ],
            with_defaults: false,
        };
        let RelayMode::Custom(map) = own.relay_mode().unwrap() else {
            panic!("a custom map expected");
        };
        assert_eq!(map.len(), 2);
        let b: RelayUrl = "https://relay-b.example.com".parse().unwrap();
        assert_eq!(map.get(&b).unwrap().auth_token.as_deref(), Some("pass"));

        let mixed = RelayChoice::Custom {
            relays: vec![RelaySpec::new("https://relay-a.example.com")],
            with_defaults: true,
        };
        let RelayMode::Custom(map) = mixed.relay_mode().unwrap() else {
            panic!("a custom map expected");
        };
        assert_eq!(map.len(), RelayMode::Default.relay_map().len() + 1);

        let broken = RelayChoice::Custom {
            relays: vec![RelaySpec::new("not a url")],
            with_defaults: true,
        };
        assert_eq!(broken.relay_mode().unwrap_err().url, "not a url");
    }
}
