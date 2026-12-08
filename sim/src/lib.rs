pub mod actor;
pub mod catalog;
pub mod fuel;
pub mod model;
pub mod output;
pub mod routing;
mod trip_paths;

use actor::Actor;
use anyhow::{Context, Result, ensure};
use catalog::Catalog;
use model::{ActorOutput, TICK, Vehicle, VehicleType};
use rayon::prelude::*;
use routing::RouteLookup;
use serde::{Deserialize, Serialize};

pub mod speed_limits;
#[cfg(test)]
mod test_support;

pub const SNAPSHOT_VERSION: u32 = 5;

#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    pub version: u32,
    pub seed: u64,
    pub start_ts: i64,
    pub next_ts: i64,
    pub catalog: Catalog,
    actors: Vec<Actor>,
}

impl Snapshot {
    pub fn new(seed: u64, start_ts: i64, catalog: Catalog) -> Self {
        let actors = catalog
            .vehicles
            .iter()
            .map(|vehicle| Actor::new(seed, vehicle, &catalog, start_ts))
            .collect();
        Self {
            version: SNAPSHOT_VERSION,
            seed,
            start_ts,
            next_ts: start_ts,
            catalog,
            actors,
        }
    }

    /// Advances every actor to `end_exclusive` (live mode). Outputs are in vehicle order.
    pub fn advance<'a>(
        &mut self,
        end_exclusive: i64,
        choose_route: impl Fn(VehicleType) -> &'a (dyn RouteLookup + 'a) + Sync,
    ) -> Result<Vec<ActorOutput>> {
        self.advance_selected(end_exclusive, choose_route, None)
    }

    /// Advances only the actors owned by backfill shard `shard` of `shards`. Other actors are left
    /// untouched; `next_ts` becomes `end_exclusive`, so shard snapshots can be recombined with
    /// [`Snapshot::merge`]. Outputs are in vehicle order.
    pub fn advance_shard<'a>(
        &mut self,
        end_exclusive: i64,
        choose_route: impl Fn(VehicleType) -> &'a (dyn RouteLookup + 'a) + Sync,
        shard: usize,
        shards: usize,
    ) -> Result<Vec<ActorOutput>> {
        ensure!(shard < shards, "invalid shard {shard}/{shards}");
        self.advance_selected(end_exclusive, choose_route, Some((shard, shards)))
    }

    fn advance_selected<'a>(
        &mut self,
        end_exclusive: i64,
        choose_route: impl Fn(VehicleType) -> &'a (dyn RouteLookup + 'a) + Sync,
        shard: Option<(usize, usize)>,
    ) -> Result<Vec<ActorOutput>> {
        ensure!(
            self.version == SNAPSHOT_VERSION,
            "unsupported snapshot version"
        );
        ensure!(
            end_exclusive >= self.next_ts && end_exclusive % TICK == 0,
            "end must be an aligned timestamp at or after the snapshot"
        );
        // Collect indexed results before unwrapping them so parallel execution keeps actor order.
        let rows: Vec<_> = self
            .actors
            .par_iter_mut()
            .zip(&self.catalog.vehicles)
            .filter(|(_, vehicle)| shard.is_none_or(|(i, n)| shard_of(vehicle, n) == i))
            .map(|(actor, vehicle)| {
                actor.advance(end_exclusive, &self.catalog, choose_route(vehicle.kind))
            })
            .collect();
        let rows = rows.into_iter().collect::<Result<_>>()?;
        self.next_ts = end_exclusive;
        Ok(rows)
    }

    /// IDs of the vehicles shard `shard` of `shards` simulates, in output order.
    pub fn shard_vehicles(&self, shard: usize, shards: usize) -> Vec<u32> {
        self.catalog
            .vehicles
            .iter()
            .filter(|vehicle| shard_of(vehicle, shards) == shard)
            .map(|vehicle| vehicle.id)
            .collect()
    }

    /// Combines shard snapshots (given in shard order) into one: each actor comes from the shard
    /// that owns it. All shards must share the version, seed, window and catalog.
    pub fn merge(shards: Vec<Snapshot>) -> Result<Snapshot> {
        let count = shards.len();
        ensure!(count > 0, "no shard snapshots");
        let catalog = serde_json::to_vec(&shards[0].catalog)?;
        for (index, shard) in shards.iter().enumerate() {
            ensure!(
                shard.version == SNAPSHOT_VERSION,
                "shard {index}: unsupported snapshot version {}",
                shard.version
            );
            ensure!(
                (shard.seed, shard.start_ts, shard.next_ts)
                    == (shards[0].seed, shards[0].start_ts, shards[0].next_ts),
                "shard {index}: seed or time window differs from shard 0"
            );
            ensure!(
                shard.actors.len() == shard.catalog.vehicles.len()
                    && serde_json::to_vec(&shard.catalog)? == catalog,
                "shard {index}: catalog differs from shard 0"
            );
        }
        let (seed, start_ts, next_ts) = (shards[0].seed, shards[0].start_ts, shards[0].next_ts);
        let mut sources: Vec<_> = shards.into_iter().map(|s| s.actors.into_iter()).collect();
        let mut merged = Snapshot {
            version: SNAPSHOT_VERSION,
            seed,
            start_ts,
            next_ts,
            catalog: serde_json::from_slice(&catalog)?,
            actors: Vec::new(),
        };
        let mut actors = Vec::with_capacity(merged.catalog.vehicles.len());
        for vehicle in &merged.catalog.vehicles {
            let owner = shard_of(vehicle, count);
            let mut chosen = None;
            for (index, source) in sources.iter_mut().enumerate() {
                let actor = source.next().context("shard has too few actors")?;
                if index == owner {
                    chosen = Some(actor);
                }
            }
            let actor = chosen.unwrap();
            ensure!(
                actor.next_tick() >= next_ts,
                "vehicle {} was not advanced by shard {owner}; are the shards in order?",
                vehicle.id
            );
            actors.push(actor);
        }
        merged.actors = actors;
        Ok(merged)
    }
}

/// Backfill shard that owns a vehicle: shards split the fleet by home depot.
pub fn shard_of(vehicle: &Vehicle, shards: usize) -> usize {
    vehicle.depot as usize % shards
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{self, everywhere};

    #[test]
    fn sharded_backfill_merges_into_the_unsharded_result() {
        let fleet = [
            (0, VehicleType::Van),
            (1, VehicleType::Van),
            (0, VehicleType::Ute),
            (1, VehicleType::Ute),
        ];
        let start = chrono::DateTime::parse_from_rfc3339("2025-03-03T00:00:00Z")
            .unwrap()
            .timestamp();
        let lookup = everywhere();
        let initial = Snapshot::new(42, start, test_support::catalog(&fleet, true));
        let initial = serde_json::to_vec(&initial).unwrap();
        let days: Vec<i64> = (1..=3).map(|d| start + d * 86_400).collect();
        let mut whole: Snapshot = serde_json::from_slice(&initial).unwrap();
        let mut expected = Vec::new();
        for &end in &days {
            expected.extend(whole.advance(end, |_| &lookup).unwrap());
        }
        let mut shards = Vec::new();
        let mut produced = Vec::new();
        for index in 0..2 {
            let mut shard: Snapshot = serde_json::from_slice(&initial).unwrap();
            let owned = shard.shard_vehicles(index, 2);
            assert_eq!(owned, if index == 0 { [0, 2] } else { [1, 3] });
            for &end in &days {
                let rows = shard.advance_shard(end, |_| &lookup, index, 2).unwrap();
                assert_eq!(rows.iter().map(|r| r.vehicle).collect::<Vec<_>>(), owned);
                produced.extend(rows);
            }
            assert_eq!(shard.next_ts, days[2]);
            shards.push(shard);
        }
        let pings = |rows: &[ActorOutput], id| {
            rows.iter()
                .filter(|r| r.vehicle == id)
                .flat_map(|r| r.pings.iter().map(|p| (p.ts, p.position.lon, p.fuel_pct)))
                .collect::<Vec<_>>()
        };
        for id in 0..4 {
            assert_eq!(pings(&produced, id), pings(&expected, id));
        }
        let reversed: Vec<Snapshot> = shards
            .iter()
            .rev()
            .map(|s| serde_json::from_slice(&serde_json::to_vec(s).unwrap()).unwrap())
            .collect();
        assert!(Snapshot::merge(reversed).is_err(), "shards out of order");
        let merged = Snapshot::merge(shards).unwrap();
        assert_eq!(
            serde_json::to_vec(&merged).unwrap(),
            serde_json::to_vec(&whole).unwrap()
        );
    }
}
