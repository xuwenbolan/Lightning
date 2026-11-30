//! Automatic proxy configuration (PAC / WPAD), evaluated by the operating system
//! (docs/proxy-and-routes.md §3, work package P6): WinHTTP on Windows, CFNetwork on macOS.
//! Linux has no system PAC engine; there, PAC stays "detected, not used" and traffic goes
//! direct (or through the fixed proxy of the same settings).
//!
//! HTTP clients decide their proxy synchronously, so answers are looked up in a cache that
//! is filled in the background ([`PacCache`]); [`NetEnv::prepare`](crate::NetEnv::prepare)
//! and the client factory wait (briefly) for the answer of a destination before its first
//! connection.

use crate::endpoint::{ProxyEndpoint, ProxyScheme};
use crate::plan::{PacAnswer, PacLookup};
use crate::snapshot::PacSource;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use url::Url;

/// How long an answer is used before the script is asked again.
const ANSWER_TTL: Duration = Duration::from_secs(15 * 60);
/// How long a failure is remembered before the script is tried again.
const FAILURE_TTL: Duration = Duration::from_secs(60);
/// The longest one evaluation may take (fetching the script included).
pub const EVALUATION_TIMEOUT: Duration = Duration::from_secs(5);

/// One entry of a PAC answer, in order of preference.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PacEntry {
    Direct,
    Proxy(ProxyEndpoint),
}

/// The script could not be fetched or run, or it gave nothing usable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the automatic proxy configuration could not be used: {0}")]
pub struct PacError(pub String);

/// What evaluates a PAC script for a URL: the operating system in production
/// ([`crate::sys::evaluate_pac`]), a stand-in in tests. Blocking.
pub type PacEvaluator =
    std::sync::Arc<dyn Fn(&PacSource, &Url) -> Result<Vec<PacEntry>, PacError> + Send + Sync>;

/// The answer the first entry gives (the parsers keep only entries Lightning can use).
pub fn first_usable(entries: &[PacEntry]) -> Option<PacAnswer> {
    entries.first().map(|entry| match entry {
        PacEntry::Direct => PacAnswer::Direct,
        PacEntry::Proxy(proxy) => PacAnswer::Proxy(proxy.clone()),
    })
}

/// Parse a PAC result in the script's own syntax: `PROXY h:p; HTTPS h:p; SOCKS5 h:p;
/// SOCKS h:p; DIRECT`. Unknown entries are skipped.
pub fn parse_pac_result(raw: &str) -> Vec<PacEntry> {
    raw.split(';')
        .filter_map(|entry| {
            let mut words = entry.split_whitespace();
            let kind = words.next()?.to_ascii_uppercase();
            if kind == "DIRECT" {
                return Some(PacEntry::Direct);
            }
            let address = words.next()?;
            let scheme = match kind.as_str() {
                "PROXY" | "HTTP" => "http",
                "HTTPS" => "https",
                "SOCKS" | "SOCKS5" => "socks5h",
                "SOCKS4" => "socks4a",
                _ => return None,
            };
            ProxyEndpoint::parse(&format!("{scheme}://{address}"))
                .ok()
                .map(PacEntry::Proxy)
        })
        .collect()
}

/// Parse the proxy list WinHTTP gives (`WINHTTP_PROXY_INFO.lpszProxy`): entries separated
/// by `;` or spaces, each `host:port`, `scheme://host:port` or `scheme=host:port` (the entry
/// for that destination scheme). WinHTTP speaks only HTTP to proxies.
pub fn parse_winhttp_list(raw: &str, target_scheme: &str) -> Vec<PacEntry> {
    raw.split([';', ' ', '\t'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| match entry.split_once('=') {
            Some((scheme, address)) if scheme.eq_ignore_ascii_case(target_scheme) => {
                Some(address.to_owned())
            }
            Some(_) => None,
            None => Some(entry.to_owned()),
        })
        .filter_map(|address| {
            let address = if address.contains("://") {
                address
            } else {
                format!("http://{address}")
            };
            ProxyEndpoint::parse(&address).ok()
        })
        .filter(|proxy| matches!(proxy.scheme, ProxyScheme::Http | ProxyScheme::Https))
        .map(PacEntry::Proxy)
        .collect()
}

/// What a PAC script is asked about for `url`: its origin only (`scheme://host:port/`). The
/// answer is cached per origin anyway, and a path, query or user name (a share link's
/// signature, an account name) is nothing a script, possibly fetched from the network,
/// needs to see. Browsers strip https URLs the same way.
pub(crate) fn evaluation_target(url: &Url) -> Url {
    let mut target = url.clone();
    let _ = target.set_username("");
    let _ = target.set_password(None);
    target.set_path("/");
    target.set_query(None);
    target.set_fragment(None);
    target
}

/// The cache key of a destination: one answer per scheme, host and port (PAC scripts see
/// the whole URL, but in practice decide by host).
pub(crate) fn destination_key(url: &Url) -> String {
    format!(
        "{}://{}:{}",
        url.scheme(),
        url.host_str().unwrap_or_default().to_ascii_lowercase(),
        url.port_or_known_default().unwrap_or_default()
    )
}

/// The answer of a destination, cached.
struct Entry {
    lookup: PacLookup,
    until: Instant,
    /// An evaluation started then and has not finished. A hung one (WPAD can hang well
    /// past [`EVALUATION_TIMEOUT`]) is not started again before [`FAILURE_TTL`], so a
    /// destination asked about often does not pile up threads.
    running_since: Option<Instant>,
}

/// The cached PAC answers of one environment, and the evaluations running.
#[derive(Default)]
pub(crate) struct PacCache {
    entries: Mutex<HashMap<(PacSource, String), Entry>>,
}

impl PacCache {
    /// The cached answer; `Pending` when there is none (or it is stale).
    pub(crate) fn lookup(&self, source: &PacSource, url: &Url) -> PacLookup {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match entries.get(&(source.clone(), destination_key(url))) {
            Some(entry) if entry.until > Instant::now() => entry.lookup.clone(),
            _ => PacLookup::Pending,
        }
    }

    /// Mark the destination as being evaluated. `false` when it already is (or is
    /// answered): then the caller does not start another evaluation.
    pub(crate) fn begin(&self, source: &PacSource, url: &Url) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (source.clone(), destination_key(url));
        let now = Instant::now();
        match entries.get(&key) {
            Some(entry) if entry.until > now => false,
            Some(Entry {
                running_since: Some(since),
                ..
            }) if now.duration_since(*since) < FAILURE_TTL => false,
            _ => {
                // In flight: Pending, held for as long as an evaluation may take.
                entries.insert(
                    key,
                    Entry {
                        lookup: PacLookup::Pending,
                        until: now + EVALUATION_TIMEOUT,
                        running_since: Some(now),
                    },
                );
                true
            }
        }
    }

    pub(crate) fn finish(
        &self,
        source: &PacSource,
        url: &Url,
        result: Result<Vec<PacEntry>, PacError>,
    ) {
        let lookup = match result.as_deref().map(first_usable) {
            Ok(Some(answer)) => PacLookup::Answer(answer),
            _ => PacLookup::Failed,
        };
        let ttl = match lookup {
            PacLookup::Answer(_) => ANSWER_TTL,
            _ => FAILURE_TTL,
        };
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.insert(
            (source.clone(), destination_key(url)),
            Entry {
                lookup,
                until: Instant::now() + ttl,
                running_since: None,
            },
        );
    }

    /// Forget every answer (the network or the configuration changed).
    pub(crate) fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(raw: &str) -> PacEntry {
        PacEntry::Proxy(ProxyEndpoint::parse(raw).unwrap())
    }

    #[test]
    fn pac_syntax() {
        assert_eq!(
            parse_pac_result("PROXY 127.0.0.1:7890; SOCKS5 127.0.0.1:7891;DIRECT"),
            vec![
                ep("http://127.0.0.1:7890"),
                ep("socks5h://127.0.0.1:7891"),
                PacEntry::Direct
            ]
        );
        assert_eq!(
            parse_pac_result("HTTPS proxy.example:443; BOGUS x:1; PROXY"),
            vec![ep("https://proxy.example:443")]
        );
        assert_eq!(parse_pac_result(""), vec![]);
    }

    #[test]
    fn winhttp_lists() {
        assert_eq!(
            parse_winhttp_list("10.0.0.1:8080; 10.0.0.2:8080", "https"),
            vec![ep("http://10.0.0.1:8080"), ep("http://10.0.0.2:8080")]
        );
        assert_eq!(
            parse_winhttp_list("http=h1:80;https=h2:443", "https"),
            vec![ep("http://h2:443")]
        );
        assert_eq!(
            parse_winhttp_list("socks=h:1080", "https"),
            Vec::<PacEntry>::new()
        );
    }

    #[test]
    fn the_cache_answers_once_evaluated_and_forgets_failures_soon() {
        let cache = PacCache::default();
        let source = PacSource::Wpad;
        let url = Url::parse("https://Example.com/a").unwrap();
        let same_host = Url::parse("https://example.com/b").unwrap();
        assert_eq!(cache.lookup(&source, &url), PacLookup::Pending);
        assert!(cache.begin(&source, &url));
        assert!(!cache.begin(&source, &same_host), "one evaluation per host");
        cache.finish(&source, &url, Ok(vec![PacEntry::Direct]));
        assert_eq!(
            cache.lookup(&source, &same_host),
            PacLookup::Answer(PacAnswer::Direct)
        );
        let other = Url::parse("https://other.example/").unwrap();
        assert!(cache.begin(&source, &other));
        cache.finish(&source, &other, Err(PacError("no script".into())));
        assert_eq!(cache.lookup(&source, &other), PacLookup::Failed);
        cache.clear();
        assert_eq!(cache.lookup(&source, &url), PacLookup::Pending);
    }

    #[test]
    fn a_hung_evaluation_is_not_started_again_at_once() {
        let cache = PacCache::default();
        let source = PacSource::Wpad;
        let url = Url::parse("https://slow.example/").unwrap();
        assert!(cache.begin(&source, &url));
        // The evaluation outlives its timeout: the answer is still pending, and no second
        // evaluation starts while the first may still be running.
        let key = (source.clone(), destination_key(&url));
        let Some(past) = Instant::now().checked_sub(FAILURE_TTL + Duration::from_secs(1)) else {
            return; // A clock this close to its start cannot go back that far.
        };
        cache.entries.lock().unwrap().get_mut(&key).unwrap().until = past;
        assert_eq!(cache.lookup(&source, &url), PacLookup::Pending);
        assert!(!cache.begin(&source, &url));
        // Long after, it may be tried again.
        cache
            .entries
            .lock()
            .unwrap()
            .get_mut(&key)
            .unwrap()
            .running_since = Some(past);
        assert!(cache.begin(&source, &url));
    }

    #[test]
    fn scripts_see_only_the_origin() {
        let url = Url::parse("https://alice:pw@dav.example.com:8443/d/file?sign=abc#x").unwrap();
        assert_eq!(
            evaluation_target(&url).as_str(),
            "https://dav.example.com:8443/"
        );
        assert_eq!(
            destination_key(&evaluation_target(&url)),
            destination_key(&url)
        );
    }
}
