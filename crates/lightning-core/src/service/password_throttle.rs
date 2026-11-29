//! Slowing down password guessing against a share.
//!
//! Whoever holds a link can try passwords against it, and each try costs this machine an
//! Argon2 run. Two budgets hold that back. One is per node and share, so that a person who
//! mistypes waits a little and a script waits a lot. The other is per share whatever the
//! node, because node ids are free: a guesser who makes a new one for every try runs into
//! this one. Past its free tries a share takes one attempt at a time, further and further
//! apart, and that slows down honest receivers as well for as long as the guessing lasts:
//! the price of not letting a link holder lock the share for good.
//!
//! An attempt that is refused here is never checked, so it tells the guesser nothing, not
//! even when it carried the right password.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Wrong passwords one node may send for one share before it has to wait.
const NODE_FREE_FAILURES: u32 = 3;
/// A node's first wait, doubled by each further failure.
const NODE_FIRST_WAIT: Duration = Duration::from_secs(30);
const NODE_MAX_WAIT: Duration = Duration::from_secs(15 * 60);

/// Wrong passwords a share takes, from all nodes together, before attempts are spaced out.
const SHARE_FREE_FAILURES: u32 = 10;
/// The first spacing between attempts on a throttled share, doubled every
/// [`SHARE_STEP_FAILURES`] further failures.
const SHARE_FIRST_WAIT: Duration = Duration::from_secs(30);
const SHARE_STEP_FAILURES: u32 = 10;
const SHARE_MAX_WAIT: Duration = Duration::from_secs(10 * 60);

/// Failures are forgotten once nobody has failed for this long. Longer than the longest
/// wait above, so that waiting a penalty out is not also what clears it.
const QUIET_RESET: Duration = Duration::from_secs(60 * 60);

/// Entries kept at most. Only shares that exist and have a password get one, and only after
/// a failure, but the nodes failing against them are the guesser's to make.
const MAX_SHARES: usize = 1024;
const MAX_NODES: usize = 4096;

#[derive(Debug, Clone, Copy)]
struct Bucket {
    failures: u32,
    /// Attempts being checked right now. They count against the budget as if they had
    /// failed, or a burst sent at once would all get through before the first result.
    pending: u32,
    last_failure: Instant,
    /// When the next attempt may be made, once the free failures are used up.
    next_attempt: Instant,
}

impl Bucket {
    fn new(now: Instant) -> Self {
        Self {
            failures: 0,
            pending: 0,
            last_failure: now,
            next_attempt: now,
        }
    }

    fn is_stale(&self, now: Instant) -> bool {
        self.pending == 0 && now.saturating_duration_since(self.last_failure) >= QUIET_RESET
    }

    /// Nothing failed and nothing is being checked: there is nothing to remember.
    fn is_blank(&self) -> bool {
        self.failures == 0 && self.pending == 0
    }

    /// How long until an attempt may be made, `None` if now. `free` failures cost nothing;
    /// after that, attempts go one at a time, each after its wait.
    fn wait(&self, free: u32, now: Instant) -> Option<Duration> {
        if self.failures + self.pending < free {
            return None;
        }
        if self.failures < free || self.pending > 0 {
            // The free tries are all in flight, or the one spaced attempt is.
            return Some(Duration::from_secs(1));
        }
        let wait = self.next_attempt.saturating_duration_since(now);
        (!wait.is_zero()).then_some(wait)
    }
}

fn node_wait(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(NODE_FREE_FAILURES).min(16);
    NODE_FIRST_WAIT
        .saturating_mul(1 << doublings)
        .min(NODE_MAX_WAIT)
}

fn share_wait(failures: u32) -> Duration {
    let doublings = (failures.saturating_sub(SHARE_FREE_FAILURES) / SHARE_STEP_FAILURES).min(16);
    SHARE_FIRST_WAIT
        .saturating_mul(1 << doublings)
        .min(SHARE_MAX_WAIT)
}

#[derive(Debug, Default)]
struct Buckets {
    shares: HashMap<Uuid, Bucket>,
    nodes: HashMap<(Uuid, String), Bucket>,
}

impl Buckets {
    fn share(&mut self, share: Uuid, now: Instant) -> &mut Bucket {
        if !self.shares.contains_key(&share) && self.shares.len() >= MAX_SHARES {
            self.shares.retain(|_, bucket| !bucket.is_stale(now));
            if self.shares.len() >= MAX_SHARES {
                // Still full of shares under attack: the one that has been left alone the
                // longest gives up its place.
                let oldest = self
                    .shares
                    .iter()
                    .min_by_key(|(_, bucket)| bucket.last_failure)
                    .map(|(id, _)| *id);
                if let Some(oldest) = oldest {
                    self.shares.remove(&oldest);
                }
            }
        }
        self.shares.entry(share).or_insert_with(|| Bucket::new(now))
    }

    /// The bucket of one node on one share. `None` when the table is full of nodes that are
    /// still failing: then this node is held back by the share's budget alone, which is the
    /// one that cannot be dodged.
    fn node(&mut self, share: Uuid, node: &str, now: Instant) -> Option<&mut Bucket> {
        let key = (share, node.to_owned());
        if !self.nodes.contains_key(&key) && self.nodes.len() >= MAX_NODES {
            self.nodes.retain(|_, bucket| !bucket.is_stale(now));
            if self.nodes.len() >= MAX_NODES {
                return None;
            }
        }
        Some(self.nodes.entry(key).or_insert_with(|| Bucket::new(now)))
    }
}

/// What [`PasswordThrottle`] remembers about failed password attempts.
#[derive(Debug, Default)]
pub(crate) struct PasswordThrottle {
    buckets: Mutex<Buckets>,
}

/// A password attempt that was let through and is being checked. Report the result with
/// [`finish`](Self::finish). Dropped without one (the request was abandoned) it counts as
/// neither: nobody learned anything from it.
pub(crate) struct Attempt<'a> {
    throttle: &'a PasswordThrottle,
    share: Uuid,
    node: String,
    open: bool,
}

/// What a wrong password did to the share's budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Still within the free tries.
    Counted,
    /// This one used up the share's free tries: attempts are spaced out from now on.
    ShareThrottled,
}

impl PasswordThrottle {
    /// Ask to check a password for `share` sent by `node`. `Err` is how long to wait before
    /// asking again, and means the password must not be looked at.
    pub(crate) fn begin(
        &self,
        share: Uuid,
        node: &str,
        now: Instant,
    ) -> Result<Attempt<'_>, Duration> {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        buckets.shares.retain(|_, bucket| !bucket.is_stale(now));
        buckets.nodes.retain(|_, bucket| !bucket.is_stale(now));

        let node_wait = buckets
            .nodes
            .get(&(share, node.to_owned()))
            .and_then(|bucket| bucket.wait(NODE_FREE_FAILURES, now));
        let share_wait = buckets
            .shares
            .get(&share)
            .and_then(|bucket| bucket.wait(SHARE_FREE_FAILURES, now));
        if let Some(wait) = node_wait.max(share_wait) {
            return Err(wait);
        }

        buckets.share(share, now).pending += 1;
        if let Some(bucket) = buckets.node(share, node, now) {
            bucket.pending += 1;
        }
        Ok(Attempt {
            throttle: self,
            share,
            node: node.to_owned(),
            open: true,
        })
    }

    fn settle(&self, share: Uuid, node: &str, outcome: Option<bool>, now: Instant) -> Failure {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let mut throttled = false;
        if let Some(bucket) = buckets.shares.get_mut(&share) {
            bucket.pending = bucket.pending.saturating_sub(1);
            if outcome == Some(false) {
                bucket.failures += 1;
                bucket.last_failure = now;
                if bucket.failures >= SHARE_FREE_FAILURES {
                    bucket.next_attempt = now + share_wait(bucket.failures);
                    throttled = bucket.failures == SHARE_FREE_FAILURES;
                }
            }
        }
        if buckets.shares.get(&share).is_some_and(Bucket::is_blank) {
            buckets.shares.remove(&share);
        }
        let key = (share, node.to_owned());
        if let Some(bucket) = buckets.nodes.get_mut(&key) {
            bucket.pending = bucket.pending.saturating_sub(1);
            match outcome {
                // The node knows the password: its earlier typos are forgiven. The share's
                // count stays, since a guesser cannot produce a success to reset it with.
                Some(true) => bucket.failures = 0,
                Some(false) => {
                    bucket.failures += 1;
                    bucket.last_failure = now;
                    if bucket.failures >= NODE_FREE_FAILURES {
                        bucket.next_attempt = now + node_wait(bucket.failures);
                    }
                }
                None => {}
            }
            if bucket.is_blank() {
                buckets.nodes.remove(&key);
            }
        }
        if throttled {
            Failure::ShareThrottled
        } else {
            Failure::Counted
        }
    }

    #[cfg(test)]
    fn tracked(&self) -> (usize, usize) {
        let buckets = self.buckets.lock().unwrap();
        (buckets.shares.len(), buckets.nodes.len())
    }
}

impl Attempt<'_> {
    /// The password was checked: `correct` or not.
    pub(crate) fn finish(mut self, correct: bool, now: Instant) -> Failure {
        self.open = false;
        self.throttle
            .settle(self.share, &self.node, Some(correct), now)
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if self.open {
            self.throttle
                .settle(self.share, &self.node, None, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn fail(throttle: &PasswordThrottle, share: Uuid, node: &str, now: Instant) -> Failure {
        throttle
            .begin(share, node, now)
            .expect("attempt allowed")
            .finish(false, now)
    }

    #[test]
    fn a_node_that_keeps_failing_waits_longer_each_time() {
        let throttle = PasswordThrottle::default();
        let share = Uuid::new_v4();
        let mut now = Instant::now();

        for _ in 0..NODE_FREE_FAILURES {
            fail(&throttle, share, "guesser", now);
            now += SECOND;
        }
        // The free tries are used up: nothing is checked for half a minute, right or wrong.
        let wait = throttle.begin(share, "guesser", now).err().unwrap();
        assert!(wait > Duration::from_secs(25) && wait <= NODE_FIRST_WAIT);
        // Somebody else is not held back by it.
        throttle
            .begin(share, "friend", now)
            .unwrap()
            .finish(true, now);

        // After the wait one attempt is allowed, and failing it doubles the next wait.
        now += NODE_FIRST_WAIT;
        fail(&throttle, share, "guesser", now);
        let wait = throttle.begin(share, "guesser", now).err().unwrap();
        assert_eq!(wait, NODE_FIRST_WAIT * 2);
        now += NODE_FIRST_WAIT * 2;
        fail(&throttle, share, "guesser", now);
        assert_eq!(
            throttle.begin(share, "guesser", now).err().unwrap(),
            NODE_FIRST_WAIT * 4
        );

        // The wait never grows past its cap.
        for _ in 0..20 {
            now += NODE_MAX_WAIT;
            fail(&throttle, share, "guesser", now);
        }
        assert_eq!(
            throttle.begin(share, "guesser", now).err().unwrap(),
            NODE_MAX_WAIT
        );
    }

    #[test]
    fn the_right_password_forgives_a_nodes_typos() {
        let throttle = PasswordThrottle::default();
        let share = Uuid::new_v4();
        let now = Instant::now();
        for _ in 0..NODE_FREE_FAILURES - 1 {
            fail(&throttle, share, "typist", now);
        }
        throttle
            .begin(share, "typist", now)
            .unwrap()
            .finish(true, now);
        // A clean slate: the full number of free tries again.
        for _ in 0..NODE_FREE_FAILURES {
            fail(&throttle, share, "typist", now);
        }
        assert!(throttle.begin(share, "typist", now).is_err());
    }

    /// Node ids cost nothing, so a guesser uses a new one for every try. The share's own
    /// budget is what stops that.
    #[test]
    fn fresh_node_ids_do_not_get_around_the_shares_budget() {
        let throttle = PasswordThrottle::default();
        let (share, other_share) = (Uuid::new_v4(), Uuid::new_v4());
        let mut now = Instant::now();

        for i in 0..SHARE_FREE_FAILURES - 1 {
            assert_eq!(
                fail(&throttle, share, &format!("node-{i}"), now),
                Failure::Counted
            );
        }
        assert_eq!(
            fail(&throttle, share, "the-tenth", now),
            Failure::ShareThrottled
        );
        // From here on a node nobody has seen is turned away like everyone else.
        let wait = throttle.begin(share, "brand-new", now).err().unwrap();
        assert_eq!(wait, SHARE_FIRST_WAIT);
        // Another share is not affected.
        assert!(throttle.begin(other_share, "brand-new", now).is_ok());

        // One attempt per wait, whoever makes it; while it is being checked no second one.
        now += SHARE_FIRST_WAIT;
        let checking = throttle.begin(share, "a", now).unwrap();
        assert!(throttle.begin(share, "b", now).is_err());
        assert_eq!(checking.finish(false, now), Failure::Counted);
        assert_eq!(
            throttle.begin(share, "b", now).err().unwrap(),
            SHARE_FIRST_WAIT
        );

        // The spacing doubles every ten further failures, up to its cap.
        let mut tries = 0;
        let started = now;
        while now < started + Duration::from_secs(24 * 3600) {
            now += SECOND;
            if let Ok(attempt) = throttle.begin(share, &format!("n-{tries}"), now) {
                attempt.finish(false, now);
                tries += 1;
            }
        }
        // A day of guessing as fast as allowed: between one and two hundred tries, where
        // the CPU alone would let through tens of thousands.
        assert!(tries > 100 && tries < 200, "{tries}");
        now += SHARE_MAX_WAIT;
        fail(&throttle, share, "late", now);
        assert_eq!(
            throttle.begin(share, "later", now).err().unwrap(),
            SHARE_MAX_WAIT
        );

        // The right password does not get past a throttled share either, and does not
        // reset it: only time without failures does.
        now += SHARE_MAX_WAIT;
        throttle
            .begin(share, "owner's friend", now)
            .unwrap()
            .finish(true, now);
        now += QUIET_RESET;
        for i in 0..SHARE_FREE_FAILURES - 1 {
            assert_eq!(
                fail(&throttle, share, &format!("again-{i}"), now),
                Failure::Counted
            );
        }
    }

    #[test]
    fn a_burst_sent_at_once_cannot_overrun_the_free_tries() {
        let throttle = PasswordThrottle::default();
        let share = Uuid::new_v4();
        let now = Instant::now();
        // All of them arrive before any has been checked.
        let in_flight: Vec<_> = (0..SHARE_FREE_FAILURES * 3)
            .filter_map(|i| throttle.begin(share, &format!("node-{i}"), now).ok())
            .collect();
        assert_eq!(in_flight.len() as u32, SHARE_FREE_FAILURES);
        // An attempt that is abandoned gives its place back without counting as a failure.
        drop(in_flight);
        assert!(throttle.begin(share, "after", now).is_ok());
    }

    #[test]
    fn what_is_remembered_is_bounded_and_forgotten_when_quiet() {
        let throttle = PasswordThrottle::default();
        let now = Instant::now();
        // More shares than the table holds, and more failing nodes: each share stays
        // within its free tries, so nothing here is waiting.
        for _ in 0..MAX_SHARES + 200 {
            let share = Uuid::new_v4();
            for node in 0..4 {
                fail(&throttle, share, &format!("node-{node}"), now);
            }
        }
        let (shares, nodes) = throttle.tracked();
        assert_eq!(shares, MAX_SHARES);
        assert_eq!(nodes, MAX_NODES);
        // A node that could not be tracked is still held back by its share's budget.
        let share = Uuid::new_v4();
        for i in 0..SHARE_FREE_FAILURES {
            fail(&throttle, share, &format!("untracked-{i}"), now);
        }
        assert!(throttle.begin(share, "one more", now).is_err());

        // Left alone for long enough, nothing is remembered.
        let later = now + QUIET_RESET + SHARE_MAX_WAIT;
        let attempt = throttle.begin(Uuid::new_v4(), "anyone", later).unwrap();
        assert_eq!(throttle.tracked(), (1, 1));
        drop(attempt);
        assert_eq!(throttle.tracked(), (0, 0));
    }
}
