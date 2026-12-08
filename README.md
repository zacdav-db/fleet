# Fleet

A live map of 3,000 simulated vans, trucks and service utes driving real Australian roads, built on Databricks.

![fleet-live app: national view, Sydney, following a van at street level, replaying its day](media/fleet-live.gif)

- Vehicles follow OpenStreetMap roads (OSRM routing, OSM speed limits) and run 24/7 shift rosters out of 30 real depot sites.
- One year of history sits in Delta; current positions and recent events sit in Lakebase.
- A continuous job keeps the fleet moving in real time and streams telemetry to Delta with Zerobus.
- Everything is one Databricks Asset Bundle on serverless compute.

## How it fits together

```mermaid
flowchart LR
    osm[(OpenStreetMap<br/>Australia extract)] --> gen
    subgraph gen [fleet-generate job]
        prep[OSM prep<br/>roads, speed limits,<br/>fuel stations, depot sites] --> osrm[OSRM graphs<br/>car + truck]
        osrm --> cat[catalog] --> bf[backfill<br/>30 depot shards] --> load[load]
    end
    bf --> raw[(raw volume<br/>Parquet)]
    load --> delta[(Delta<br/>year of history)]
    load --> lb[(Lakebase<br/>live + hot history)]
    bf --> snap[(snapshot)]
    snap --> live[fleet-live-simulator<br/>continuous job]
    live -->|positions, events| lb
    live -->|telemetry, events<br/>via Zerobus| delta
    lb --> app[fleet-live app]
    delta --> app
```

| Piece | Where | What it does |
| --- | --- | --- |
| `sim/` | Rust | The simulator: builds the fleet catalog, backfills history in shards, runs the live clock |
| `pipeline/` | Python | Job tasks: OSM prep, OSRM without Docker, Delta and Lakebase loads, the live writer |
| `sql/` | SQL | Delta table definitions and the daily summary |
| `app/` | FastAPI + React | The map |
| `resources/`, `databricks.yml` | Bundle | Schema, volumes, Lakebase, both jobs, the app |
| `scripts/` | Shell | One-time workspace setup and the frontend build hook |

## Deploy

Needs a Unity Catalog workspace with serverless jobs, Databricks Apps, Lakebase and Zerobus, and workspace admin
for the one-time setup.

```sh
scripts/bootstrap_ingest_sp.sh <cli-profile>       # once: Zerobus service principal + secret scope; prints its ID
cp targets.example.yml targets.local.yml           # fill in host, profile, catalog, Zerobus endpoint, that ID
databricks bundle deploy                           # schema, volumes, Lakebase, jobs, app
databricks bundle run fleet_generate               # builds the dataset, then starts the live simulator
databricks bundle run fleet_app                    # starts the app
```

`targets.local.yml` is gitignored. For a quick trial run:
`databricks bundle run fleet_generate --params run=smoke,vehicles=60,days=2,shards=0` (`shards=0` means one shard
per depot).

## fleet-generate

```mermaid
flowchart TD
    dl[download_osm] --> roads & limits[speed_limits] & fuel[fuel_stations] & depots[depot_sites]
    roads --> car[graph_car] & truck[graph_truck]
    bin[fleetsim_binary]
    car & truck & limits & fuel & depots & bin --> catalog
    catalog --> backfill[[backfill × 30 shards]]
    backfill --> merge[merge_snapshots]
    stop[stop_live] --> grants
    backfill & stop --> load_delta --> load_lakebase
    grants --> load_lakebase
    merge & load_lakebase --> publish
```

Every task is a 2-core serverless task, so the year of history is split into one shard per depot that run in parallel.
OSM files, OSRM graphs and the compiled simulator are cached in the `assets` volume and rebuilt only when their inputs change.
`publish` writes `assets/CURRENT.json`; the live job waits for it, then resumes the merged snapshot.

## A vehicle's day

```mermaid
stateDiagram-v2
    [*] --> Parked: in its yard bay at the depot
    Parked --> PreTrip: roster start (or depot bulk fill if fuel is low)
    PreTrip --> YardExit
    YardExit --> Driving: reach the depot entrance
    Driving --> Dwell: arrive at a customer, fuel station or rest area
    Dwell --> Driving: next stop
    Driving --> YardEntry: back at a depot
    YardEntry --> Parked: in its bay, rest until next shift
```

| Type | Share | Roster starts (local) | A shift |
| --- | --- | --- | --- |
| Van | 60% | 50% 06:30, 30% 13:00, 20% 21:00 | 10–25 deliveries, 5–15 min each, within its depot area |
| Field-service ute | 20% | 60% 07:15, 25% 12:00, 15% 19:00 | 2–5 jobs, 35–100 min each |
| Truck | 20% | 45% 05:00, 30% 13:00, 25% 19:00 | Line-haul between depots via highway service areas, with fatigue breaks |

Start times vary by up to 105 minutes. Weekends and public holidays run reduced crews. Telemetry is every 5 s with the engine on and every 5 min when parked.

## Refuelling

```mermaid
flowchart LR
    leave[Leaving a stop] --> low{Fuel below 25%?<br/>trucks: 50%}
    low -- no --> drive[Drive to next stop]
    low -- yes --> find{Diesel station near the next leg,<br/>reachable, adds ≤ 6 km?<br/>trucks: ≤ 9 km, truck access}
    find -- yes --> pump[refuel_start<br/>tank fills over 4–7.5 min<br/>refuel]
    find -- no --> drive
    pump --> drive
    shift[Shift start at depot] --> bulk{Below threshold?}
    bulk -- yes --> tank[Depot bulk tank<br/>refuel_start → refuel]
```

`low_fuel` fires when a tank drops below 15%. In the app, a vehicle shows a **Refuelling** badge and a ring on the map between `refuel_start` and `refuel`.

## Events

| Event | When |
| --- | --- |
| `speeding` | 15 s more than 10 km/h over the mapped limit |
| `harsh_accel`, `harsh_brake` | Sustained acceleration or braking above vehicle-type thresholds |
| `geofence_exit`, `geofence_enter` | Leaving or arriving at a depot |
| `excessive_idle` | Engine idling for 5 minutes at a stop |
| `low_fuel`, `refuel_start`, `refuel` | See above |
| `fault` | A diagnostic trouble code; repaired at the next shift start |

More detail: [`sim/`](sim/README.md), [`app/`](app/README.md), [`sql/`](sql/README.md).
