use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_SEEN_EVENTS: usize = 256;
const MAX_REMOTE_HASHES: usize = 64;

#[derive(Debug)]
struct GuardState {
    seen_event_ids: VecDeque<(Uuid, Instant)>,
    recent_remote_hashes: VecDeque<(String, String, Instant)>,
}

/// Multi-device clipboard echo-loop prevention engine.
/// Combines:
/// 1. Origin device filtering (`source_device_id == local_device_id` rejected on inbound)
/// 2. Global event ID deduplication cache (TTL 5 minutes, up to 256 entries)
/// 3. Multi-entry remote content hash suppression cache (handles rapid concurrent copies across 3+ devices)
#[derive(Debug)]
pub struct ClipboardEchoGuard {
    local_device_id: String,
    state: Mutex<GuardState>,
    event_ttl: Duration,
    hash_suppression_window: Duration,
}

impl ClipboardEchoGuard {
    pub fn new(
        local_device_id: String,
        event_ttl: Duration,
        hash_suppression_window: Duration,
    ) -> Self {
        Self {
            local_device_id,
            state: Mutex::new(GuardState {
                seen_event_ids: VecDeque::with_capacity(MAX_SEEN_EVENTS),
                recent_remote_hashes: VecDeque::with_capacity(MAX_REMOTE_HASHES),
            }),
            event_ttl,
            hash_suppression_window,
        }
    }

    pub fn for_device(local_device_id: String) -> Self {
        Self::new(
            local_device_id,
            Duration::from_secs(300),
            Duration::from_secs(6),
        )
    }

    /// Validate and record an inbound remote clipboard event.
    /// Returns `false` if this event originated locally or was already processed.
    pub fn accept_inbound(
        &self,
        event_id: Uuid,
        source_device_id: &str,
        content_hash: &str,
    ) -> bool {
        if source_device_id == self.local_device_id {
            return false;
        }
        let now = Instant::now();
        let mut guard = self.state.lock().expect("echo guard lock");
        self.prune_locked(&mut guard, now);

        if guard.seen_event_ids.iter().any(|(id, _)| *id == event_id) {
            return false;
        }

        if guard.seen_event_ids.len() >= MAX_SEEN_EVENTS {
            guard.seen_event_ids.pop_front();
        }
        guard.seen_event_ids.push_back((event_id, now));

        if guard.recent_remote_hashes.len() >= MAX_REMOTE_HASHES {
            guard.recent_remote_hashes.pop_front();
        }
        guard.recent_remote_hashes.push_back((
            content_hash.to_string(),
            source_device_id.to_string(),
            now,
        ));
        true
    }

    /// Check whether a locally observed clipboard change should be suppressed (because it was
    /// just written from a remote device) or broadcast as a new event.
    /// Returns `true` if the outbound broadcast should proceed (and records `event_id`).
    pub fn accept_outbound(&self, event_id: Uuid, content_hash: &str) -> bool {
        let now = Instant::now();
        let mut guard = self.state.lock().expect("echo guard lock");
        self.prune_locked(&mut guard, now);

        if guard.seen_event_ids.iter().any(|(id, _)| *id == event_id) {
            return false;
        }
        if guard
            .recent_remote_hashes
            .iter()
            .any(|(h, _, _)| h == content_hash)
        {
            return false;
        }

        if guard.seen_event_ids.len() >= MAX_SEEN_EVENTS {
            guard.seen_event_ids.pop_front();
        }
        guard.seen_event_ids.push_back((event_id, now));
        true
    }

    fn prune_locked(&self, guard: &mut GuardState, now: Instant) {
        while let Some((_, ts)) = guard.seen_event_ids.front() {
            if now.duration_since(*ts) > self.event_ttl {
                guard.seen_event_ids.pop_front();
            } else {
                break;
            }
        }
        while let Some((_, _, ts)) = guard.recent_remote_hashes.front() {
            if now.duration_since(*ts) > self.hash_suppression_window {
                guard.recent_remote_hashes.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Best-effort OS clipboard text reader/writer (gracefully degrades in headless environments).
pub fn read_system_clipboard_text() -> Option<String> {
    let mut cb = arboard::Clipboard::new().ok()?;
    cb.get_text().ok().filter(|s| !s.is_empty())
}

pub fn write_system_clipboard_text(text: &str) -> bool {
    let Ok(mut cb) = arboard::Clipboard::new() else {
        return false;
    };
    cb.set_text(text.to_string()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_device_echo_guard_dedups_event_ids_origin_and_concurrent_hashes() {
        let guard = ClipboardEchoGuard::for_device("win11-local".into());

        // 1. Self-originated inbound event must be rejected
        let self_ev = Uuid::new_v4();
        assert!(!guard.accept_inbound(self_ev, "win11-local", "h-self"));

        // 2. Concurrent rapid inbound writes from iPhone & macOS both suppress outbound echo
        let ev_ios = Uuid::new_v4();
        let ev_mac = Uuid::new_v4();
        assert!(guard.accept_inbound(ev_ios, "ios-1", "hash-ios"));
        assert!(guard.accept_inbound(ev_mac, "mac-1", "hash-mac"));

        // Duplicate event_id replay is rejected
        assert!(!guard.accept_inbound(ev_ios, "ios-1", "hash-ios"));

        // Neither concurrent remote hash triggers an outbound echo loop
        assert!(!guard.accept_outbound(Uuid::new_v4(), "hash-ios"));
        assert!(!guard.accept_outbound(Uuid::new_v4(), "hash-mac"));

        // Fresh local copy is accepted for outbound broadcast
        let local_ev = Uuid::new_v4();
        assert!(guard.accept_outbound(local_ev, "hash-brand-new"));
        // Same outbound event_id cannot be broadcast twice
        assert!(!guard.accept_outbound(local_ev, "hash-brand-new"));
    }
}
