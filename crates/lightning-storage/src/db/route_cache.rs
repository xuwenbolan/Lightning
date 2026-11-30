//! Measured proxy-or-direct choices, per network (docs/proxy-and-routes.md §5.4), so that a
//! laptop that moves between home and office starts with the right choice on each. Only
//! Lightning's own services are kept (OpenList, relays, updates, telemetry), never a host
//! from a share link, a peer's address or a file name. The network is a hash.

use super::StateDb;
use crate::StorageError;
use lightning_netenv::{CachedRoute, Candidate, RouteCacheStore};
use rusqlite::params;
use tracing::debug;

impl StateDb {
    /// The unexpired choices kept for `network` (at `now`, Unix seconds).
    pub fn route_cache_for(
        &self,
        network: &str,
        now: i64,
    ) -> Result<Vec<CachedRoute>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT destination, choice, ok, expires_at FROM route_cache \
             WHERE network = ?1 AND expires_at > ?2",
        )?;
        let rows = stmt.query_map(params![network, now], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (destination, choice, ok, expires_at) = row?;
            let choice = match choice.as_str() {
                "direct" => Candidate::Direct,
                "proxy" => Candidate::Proxy,
                _ => continue,
            };
            out.push(CachedRoute {
                destination,
                network: network.to_owned(),
                choice,
                ok,
                expires_at,
            });
        }
        Ok(out)
    }

    /// Keep `route`, replacing the choice for the same destination on the same network,
    /// and drop what has expired (at `now`).
    pub fn save_route_cache(&self, route: &CachedRoute, now: i64) -> Result<(), StorageError> {
        let choice = match route.choice {
            Candidate::Direct => "direct",
            Candidate::Proxy => "proxy",
        };
        let conn = self.conn();
        conn.execute(
            "INSERT INTO route_cache (destination, network, choice, ok, expires_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(destination, network) DO UPDATE SET \
                 choice = excluded.choice, ok = excluded.ok, \
                 expires_at = excluded.expires_at, updated_at = excluded.updated_at",
            params![
                route.destination,
                route.network,
                choice,
                route.ok,
                route.expires_at,
                now
            ],
        )?;
        conn.execute(
            "DELETE FROM route_cache WHERE expires_at <= ?1",
            params![now],
        )?;
        Ok(())
    }

    /// Forget every kept choice.
    pub fn clear_route_cache(&self) -> Result<usize, StorageError> {
        Ok(self.conn().execute("DELETE FROM route_cache", [])?)
    }
}

fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl RouteCacheStore for StateDb {
    fn load(&self, network: &str) -> Vec<CachedRoute> {
        self.route_cache_for(network, unix_now())
            .unwrap_or_else(|err| {
                debug!(%err, "could not read the route cache");
                Vec::new()
            })
    }

    fn save(&self, route: &CachedRoute) {
        if let Err(err) = self.save_route_cache(route, unix_now()) {
            debug!(%err, "could not keep a measured route");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(destination: &str, network: &str, choice: Candidate, expires_at: i64) -> CachedRoute {
        CachedRoute {
            destination: destination.into(),
            network: network.into(),
            choice,
            ok: true,
            expires_at,
        }
    }

    #[test]
    fn choices_are_kept_per_network_until_they_expire() {
        let db = StateDb::open_in_memory().unwrap();
        let dav = "openlist:dav.example.com:443|127.0.0.1:7890";
        db.save_route_cache(&route(dav, "home", Candidate::Direct, 2_000), 1_000)
            .unwrap();
        db.save_route_cache(&route(dav, "office", Candidate::Proxy, 2_000), 1_000)
            .unwrap();
        db.save_route_cache(&route(dav, "home", Candidate::Proxy, 3_000), 1_100)
            .unwrap();
        let home = db.route_cache_for("home", 1_200).unwrap();
        assert_eq!(home, vec![route(dav, "home", Candidate::Proxy, 3_000)]);
        assert_eq!(db.route_cache_for("office", 1_200).unwrap().len(), 1);
        assert!(db.route_cache_for("office", 2_000).unwrap().is_empty());
        // Saving drops what has expired.
        db.save_route_cache(
            &route("relay:r.example:443|p:1", "home", Candidate::Direct, 9_000),
            2_500,
        )
        .unwrap();
        let rows: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM route_cache", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2);
        assert_eq!(db.clear_route_cache().unwrap(), 2);
    }

    #[test]
    fn the_store_interface_reads_what_it_wrote() {
        let db = StateDb::open_in_memory().unwrap();
        let far = unix_now() + 3_600;
        RouteCacheStore::save(
            &db,
            &route("updater:github.com:443|p:1", "n", Candidate::Direct, far),
        );
        let kept = RouteCacheStore::load(&db, "n");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].choice, Candidate::Direct);
    }
}
