//! The loops that run for as long as the service is alive. Each holds only a weak reference,
//! so it ends once the service is dropped.

use super::LightningService;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tracing::warn;

/// How often trusted desktops are pinged to refresh their online state.
const PRESENCE_INTERVAL: Duration = Duration::from_secs(30);
/// How often queued direct sends are looked at (the first retry is after 30 s).
const OFFER_ROUND_INTERVAL: Duration = Duration::from_secs(10);
/// How often expired shares are looked for.
const TTL_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);
/// How often the addresses of trusted devices are saved (`peers.rs`). The node forgets a
/// peer's addresses a while after the last contact; presence pings keep that fresh.
const ADDRESS_MEMORY_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// How often remote copies of stopped OpenList shares that are still due for deletion are
/// looked for. Each share also waits out its own backoff.
const OPENLIST_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

/// When a periodic loop does its first round.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FirstRound {
    Now,
    /// The caller has just done a round itself.
    AfterOnePeriod,
}

/// Run `round` every `period` for as long as `owner` is alive.
///
/// Rounds never pile up. tokio's default is to fire every tick that was missed, back to back,
/// until the schedule is caught up; after a night asleep that is hundreds of presence rounds
/// and TTL sweeps in a row, each pinging every device. Here a late tick just moves the
/// schedule: one round on wake-up, the next a full period later. The same holds when a round
/// takes longer than its period.
fn spawn_periodic<T, F, Fut>(
    owner: &Arc<T>,
    period: Duration,
    first: FirstRound,
    round: F,
) -> JoinHandle<()>
where
    T: Send + Sync + 'static,
    F: Fn(Arc<T>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    let weak = Arc::downgrade(owner);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        if first == FirstRound::AfterOnePeriod {
            // An interval's first tick completes immediately.
            interval.tick().await;
        }
        loop {
            interval.tick().await;
            let Some(owner) = weak.upgrade() else {
                break;
            };
            round(owner).await;
        }
    })
}

/// Periodic TTL cleanup. The caller has already swept once at startup.
pub(super) fn spawn_ttl_cleanup(svc: &Arc<LightningService>) {
    // Detached: the loop stops by itself once the service is gone.
    drop(spawn_periodic(
        svc,
        TTL_CLEANUP_INTERVAL,
        FirstRound::AfterOnePeriod,
        |svc| async move {
            if let Err(err) = svc.run_ttl_cleanup_once().await {
                warn!(%err, "TTL cleanup tick encountered an error");
            }
        },
    ));
}

/// Offer queued direct sends again as they fall due, and keep offers tidy. The first round
/// offers every queued send whatever its schedule says.
///
/// It runs one period after start, not at once: right at start the presence round pings the
/// devices and then offers to those that answered. Dialling the same peer twice at once in
/// the first moments of a fresh endpoint left a connection that kept `Endpoint::close`
/// waiting forever (iroh 1.5; see the lane A handoff), so the two never overlap at start.
pub(super) fn spawn_offer_rounds(svc: &Arc<LightningService>) {
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    drop(spawn_periodic(
        svc,
        OFFER_ROUND_INTERVAL,
        FirstRound::AfterOnePeriod,
        move |svc| {
            let all = first.swap(false, std::sync::atomic::Ordering::SeqCst);
            async move {
                let now = chrono::Utc::now();
                svc.sweep_offers(now);
                svc.offer_due(now, all).await;
            }
        },
    ));
}

/// Delete the OpenList copies of stopped shares in the background, retrying failures.
/// The first round runs right away: copies that a previous run could not delete, or that
/// expired while the app was closed, are dealt with without holding up startup.
pub(super) fn spawn_cloud_cleanup(svc: &Arc<LightningService>) {
    drop(spawn_periodic(
        svc,
        OPENLIST_CLEANUP_INTERVAL,
        FirstRound::Now,
        |svc| async move {
            svc.run_cloud_cleanup_once().await;
        },
    ));
}

/// Send collected telemetry. A no-op round unless the user opted in and a server is
/// configured.
pub(super) fn spawn_telemetry_flush(svc: &Arc<LightningService>) {
    drop(spawn_periodic(
        svc,
        crate::telemetry::FLUSH_INTERVAL,
        FirstRound::AfterOnePeriod,
        |svc| async move {
            svc.state.telemetry.flush().await;
        },
    ));
}

/// Prune history, logs and temp files. The first round runs right away: an install that
/// has been collecting for months is brought down to size on the first start.
pub(super) fn spawn_housekeeping(svc: &Arc<LightningService>) {
    drop(spawn_periodic(
        svc,
        super::housekeeping::HOUSEKEEPING_INTERVAL,
        FirstRound::Now,
        |svc| async move {
            // File system and database work: off the async threads.
            let _ = tokio::task::spawn_blocking(move || {
                svc.run_housekeeping_once(chrono::Utc::now());
            })
            .await;
        },
    ));
}

/// Keep the online state of trusted devices and of People fresh.
///
/// Two loops: a People round pings a few at a time and can take several ping timeouts
/// when many are offline, which must not hold back the devices' round.
pub(super) fn spawn_presence_refresh(svc: &Arc<LightningService>) {
    drop(spawn_periodic(
        svc,
        PRESENCE_INTERVAL,
        FirstRound::Now,
        |svc| async move {
            let presence = svc.refresh_presence().await;
            // A device that is back online gets what was queued for it now, not at the
            // next retry.
            let online = svc.online_device_nodes(&presence);
            if !online.is_empty() {
                svc.offer_to(&online).await;
            }
        },
    ));
    // Looks every PRESENCE_INTERVAL; a round runs only when one is due (about once a
    // minute, counted from the last round, explicit ones included).
    drop(spawn_periodic(
        svc,
        PRESENCE_INTERVAL,
        FirstRound::Now,
        |svc| async move {
            // So does a person.
            let online = svc.refresh_contact_presence_if_due().await;
            if !online.is_empty() {
                svc.offer_to(&online).await;
            }
        },
    ));
}

/// Keep the saved addresses of trusted devices current.
pub(super) fn spawn_address_memory(svc: &Arc<LightningService>) {
    drop(spawn_periodic(
        svc,
        ADDRESS_MEMORY_INTERVAL,
        FirstRound::AfterOnePeriod,
        |svc| async move {
            svc.remember_peer_addresses().await;
        },
    ));
}

/// How often files queued for phones are checked for expiry.
const OUTBOX_EXPIRY_INTERVAL: Duration = Duration::from_secs(300);

/// Drop files queued for phones once they have expired. The first round runs right away, to
/// catch up on what expired while the app was not running.
pub(super) fn spawn_outbox_expiry(svc: &Arc<LightningService>) {
    drop(spawn_periodic(
        svc,
        OUTBOX_EXPIRY_INTERVAL,
        FirstRound::Now,
        |svc| async move {
            svc.expire_outbox_once();
        },
    ));
}

/// How often pairing codes that ran out are dropped (and the UI told).
const PAIRING_EXPIRY_INTERVAL: Duration = Duration::from_secs(15);

/// Drop pairing codes nobody claimed in time, and stop a bridge that only listened for them.
pub(super) fn spawn_pairing_expiry(svc: &Arc<LightningService>) {
    drop(spawn_periodic(
        svc,
        PAIRING_EXPIRY_INTERVAL,
        FirstRound::AfterOnePeriod,
        |svc| async move {
            svc.expire_phone_pairings().await;
        },
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PERIOD: Duration = Duration::from_secs(30);

    /// Let the spawned loop run until it is waiting on its timer again.
    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    fn count_rounds(first: FirstRound) -> Arc<AtomicUsize> {
        let rounds = Arc::new(AtomicUsize::new(0));
        drop(spawn_counter(&rounds, first));
        rounds
    }

    fn spawn_counter(rounds: &Arc<AtomicUsize>, first: FirstRound) -> JoinHandle<()> {
        spawn_periodic(rounds, PERIOD, first, |rounds| async move {
            rounds.fetch_add(1, Ordering::SeqCst);
        })
    }

    #[tokio::test(start_paused = true)]
    async fn rounds_follow_the_period() {
        let now = count_rounds(FirstRound::Now);
        let later = count_rounds(FirstRound::AfterOnePeriod);
        settle().await;
        assert_eq!(now.load(Ordering::SeqCst), 1);
        assert_eq!(later.load(Ordering::SeqCst), 0);

        for expected in 1..=3 {
            tokio::time::advance(PERIOD).await;
            settle().await;
            assert_eq!(now.load(Ordering::SeqCst), 1 + expected);
            assert_eq!(later.load(Ordering::SeqCst), expected);
        }
    }

    /// The clock jumping eight hours is what a laptop waking from sleep looks like.
    #[tokio::test(start_paused = true)]
    async fn waking_from_a_long_sleep_runs_one_round_not_a_burst() {
        let rounds = count_rounds(FirstRound::Now);
        settle().await;
        assert_eq!(rounds.load(Ordering::SeqCst), 1);

        tokio::time::advance(Duration::from_secs(8 * 3600)).await;
        settle().await;
        assert_eq!(
            rounds.load(Ordering::SeqCst),
            2,
            "the 960 missed ticks must not all fire"
        );

        // And the schedule carries on from the wake-up, one round per period.
        tokio::time::advance(PERIOD - Duration::from_secs(1)).await;
        settle().await;
        assert_eq!(rounds.load(Ordering::SeqCst), 2);
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
        assert_eq!(rounds.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_round_longer_than_the_period_is_not_followed_by_a_burst() {
        let rounds = Arc::new(AtomicUsize::new(0));
        drop(spawn_periodic(
            &rounds,
            PERIOD,
            FirstRound::Now,
            |rounds| async move {
                // The first round stalls for ten periods (an unreachable server, say).
                if rounds.fetch_add(1, Ordering::SeqCst) == 0 {
                    tokio::time::sleep(PERIOD * 10).await;
                }
            },
        ));
        settle().await;
        assert_eq!(rounds.load(Ordering::SeqCst), 1);

        tokio::time::advance(PERIOD * 10).await;
        settle().await;
        assert_eq!(rounds.load(Ordering::SeqCst), 2, "one catch-up round only");

        tokio::time::advance(PERIOD).await;
        settle().await;
        assert_eq!(rounds.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn the_loop_ends_with_its_owner() {
        let rounds = Arc::new(AtomicUsize::new(0));
        let task = spawn_counter(&rounds, FirstRound::Now);
        settle().await;
        assert!(!task.is_finished());

        // The loop holds only a weak reference, so it cannot keep its owner alive ...
        drop(rounds);
        // ... and at its next tick it notices the owner is gone and stops.
        tokio::time::advance(PERIOD).await;
        settle().await;
        assert!(task.is_finished());
    }
}
