# fleetsim

The Rust simulator. The `fleet_generate` and `fleet_live` jobs run it; you don't normally call it by hand.

```mermaid
flowchart LR
    inputs[(depot-sites.json<br/>fuel-stations.json<br/>speed-limits.bin<br/>OSRM car + truck)] --> catalog
    catalog -->|catalog.json<br/>initial snapshot| b0[backfill --shard 0] & b1[backfill --shard 1] & bn[backfill --shard N]
    b0 & b1 & bn -->|Parquet tables| raw[(raw/run/shard-NN)]
    b0 & b1 & bn -->|shard snapshot.json| merge[merge-snapshots]
    merge -->|snapshot.json| live[--live]
    live -->|Arrow frames on stdout| writer[pipeline/run_live.py]
```

| Command | Reads | Writes |
| --- | --- | --- |
| `catalog --out --start --vehicles --seed` | OSRM, `--speed-limits`, `--fuel-stations`, `--depot-sites` | Initial snapshot: depots, stops, fuel stations, fleet, actor state |
| `backfill --catalog --shard --shards --days --out` | Initial snapshot, OSRM, `--speed-limits` | Parquet tables and `snapshot.json` for one shard |
| `merge-snapshots --shards --out <shard snapshots…>` | Shard snapshots, in shard order | One snapshot for live mode |
| `--live --snapshot --checkpoint` | Checkpoint (or the snapshot on first start), OSRM, `--speed-limits` | Arrow frames on stdout, checkpoint |

Every command that routes also takes `--osrm-url` (car, `:5000`), `--truck-osrm-url` (`:5001`) and `--workers`.
A shard simulates vehicles whose home depot ID modulo `--shards` equals `--shard`, so 30 shards means one depot
each. Runs are deterministic for a given seed, map extract and speed-limit index.

## What it models

| Topic | Rule |
| --- | --- |
| Fleet | 60% vans, 20% utes, 20% trucks; synthetic regos, VINs, models, drivers. 3,000+ vehicles use all 30 hubs in `data/hubs.json`, smaller fleets the first 18 |
| Depots | A real warehouse per hub. Vehicles park in yard bays and drive bay ↔ street entrance at 9 km/h |
| Customers | Up to 36 kerbside stops per depot within 13 km (7 km regional), on roads under 80 km/h, reachable both ways. Vehicles park 3 m left of the lane |
| Trucks | Fixed corridors between depots via highway service areas; 15/30/60 min breaks by hours driven |
| Rosters | One fixed day/afternoon/night pattern per vehicle; reduced weekend and holiday crews; ~3% days off; 8 h rest between shifts (10 h trucks) |
| Driving | OSRM routes; speed from the OSM limit or an estimated default, driver aggressiveness, peak-hour traffic, acceleration limits, corner and junction braking |
| Fuel | Burns with distance (more under acceleration) and when idling; see the refuelling flow in the [top README](../README.md#refuelling) |
| Maintenance | Service every 15,000 km (35,000 km trucks) and a repair the shift after a fault, both at shift start, 2–8 h parked |

## Backfill output (per shard directory)

| File | Rows |
| --- | --- |
| `telemetry/date=YYYY-MM-DD/part-*.parquet` | Every 5 s with ignition on, 5 min when parked, 30 s while refuelling |
| `trips.parquet`, `trip_paths.parquet` | One per leg; `run_id` groups a shift; paths are polyline6 with a timestamp per vertex |
| `events.parquet`, `maintenance.parquet` | Shard vehicles only |
| `vehicles`, `drivers`, `depots`, `stops` `.parquet` | Whole fleet, identical in every shard |
| `snapshot.json` | Shard state at the end of the window |

## Live mode

```mermaid
sequenceDiagram
    participant S as fleetsim --live
    participant W as run_live.py
    participant L as Lakebase
    participant Z as Zerobus → Delta
    S->>S: load checkpoint (or merged snapshot)
    loop catch-up in 5 min steps, then one 5 s tick per frame
        S->>W: flag (0 catch-up / 1 live), tick end, telemetry + events (Arrow IPC)
        W->>L: upsert live_position, insert live_events
        W->>Z: telemetry, events
        W->>S: echo tick end on stdin
    end
    S->>S: checkpoint every simulated minute
```

If a leg can't be routed, only that vehicle is affected: it skips the stop, or parks until its next shift.
