# Delta model

`pipeline/load_delta.py` runs these scripts on serverless Spark. `workspace.fleet` in the SQL is replaced with
the bundle's `<catalog>.<schema>`, and each ``parquet.`__RAW_RUN__/<table>` `` with a view over every backfill
shard in `raw/<run>/shard-NN/`. Tables are dropped and recreated, so the load can be rerun.

| Script | Creates |
| --- | --- |
| `load.sql` | Base tables from the backfill Parquet (fuel stations come from the run's `catalog.json`) |
| `serving.sql` | `vehicle_daily`, split at local midnight in each vehicle's home time zone |
| `trip_paths.sql` | `trip_paths`, simplified polylines with per-vertex timestamps for replay |

```mermaid
erDiagram
    depots ||--o{ vehicles : "home of"
    depots ||--o{ drivers : "home of"
    drivers ||--|| vehicles : drives
    vehicles ||--o{ telemetry : "5 s readings"
    vehicles ||--o{ trips : "legs"
    vehicles ||--o{ events : raises
    vehicles ||--o{ maintenance : "services, repairs"
    vehicles ||--o{ vehicle_daily : "one row per local day"
    trips ||--o| trip_paths : "replay path"
    stops ||--o{ trips : "origin / destination"
    stops ||--o| fuel_stations : "is a"

    telemetry {
        int vehicle_id
        timestamp ts
        double lat
        double lon
        float speed_kmh
        smallint speed_limit_kmh
        float fuel_pct
        string state "driving | idling | parked"
        bigint trip_id
    }
    trips {
        bigint trip_id
        bigint run_id "one shift"
        int origin_stop_id
        int destination_stop_id
        timestamp start_ts
        timestamp end_ts
        double distance_km
    }
    events {
        timestamp ts
        int vehicle_id
        string event_type
        float value
        string fuel_station_name
    }
```

`telemetry` and `events` keep growing after the load: the live job appends to them through Zerobus.

## Lakebase copy

`pipeline/load_lakebase.py` copies the data the app reads often into Postgres, in one transaction:

| Postgres table | Contents |
| --- | --- |
| `fleet.live_position` | Latest row per vehicle (then upserted every 5 s by the live job) |
| `fleet.live_events` | Last 7 days of events (the live job appends and prunes) |
| `fleet.trips` | Last 30 days of trips |
| `fleet.vehicle_daily` | All daily summaries |
| `fleet.stops` | Stop names for trip origins and destinations |
| `fleet.history_coverage` | The time windows held in Lakebase; anything outside is read from Delta |
