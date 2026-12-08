# fleet-live app

FastAPI serves the React map and a small API. Live data comes from Lakebase; history comes from Lakebase when
the requested window is cached there, otherwise from Delta through the SQL warehouse.

```mermaid
flowchart LR
    subgraph browser [Browser]
        map[deck.gl map<br/>MapLibre basemap]
        side[sidebar · event feed · vehicle panel]
    end
    subgraph api [FastAPI backend]
        livepoll[live poller<br/>every 2 s] --> livews[/api/live/ws<br/>binary frames/]
        evpoll[event poller<br/>every 2 s] --> evws[/api/events/ws/]
        hist[/api/fleet<br/>/api/vehicles/…/]
    end
    lb[(Lakebase<br/>fleet.live_position<br/>fleet.live_events<br/>hot history)] --> livepoll & evpoll & hist
    delta[(Delta via<br/>SQL warehouse)] --> hist
    livews --> map
    evws --> side
    hist --> side
```

One poller per process feeds every connected browser. The browser interpolates between frames, so vehicles
glide instead of jumping every 5 seconds.

## API

| Endpoint | Returns | Source |
| --- | --- | --- |
| `GET /api/fleet` | Vehicles and depots | Delta (cached 5 min) |
| `WS /api/live/ws`, `GET /api/live` | Latest position, speed, heading, fuel and state of every vehicle (packed binary) | Lakebase; Delta for the last 30 min if Lakebase is down |
| `WS /api/events/ws`, `GET /api/events/recent` | Last 200 events, plus each vehicle's latest refuel event | Lakebase |
| `GET /api/vehicles/{id}/daily` | Daily km, hours driving/idle/parked, fuel, event counts | Lakebase, else Delta |
| `GET /api/vehicles/{id}/trips?from&to` | Trip legs with replay paths | Lakebase + Delta paths |
| `GET /api/vehicles/{id}/events?from&to` | Events in a window | Delta |
| `GET /api/vehicles/{id}/track?from&to` | 5 s telemetry (≤ 12 h) as packed binary | Delta |
| `GET /api/vehicles/{id}/maintenance` | Services and repairs | Delta |
| `GET /api/health` | Lakebase status, feed lag (`sim_lag_s`), poll ages, last errors | — |

Before `fleet-generate` has loaded data, `/api/fleet` returns 503 and the map says so.

## What the UI shows

| Element | Behaviour |
| --- | --- |
| Map | Coloured dots nationally; rego labels from zoom 9; 3D vehicle models from zoom 11; depot names from zoom 12 |
| Sidebar | Search (rego, make, depot, driver), filter by type or driving/idling/parked, sort by rego or low fuel; a **Refuelling** badge while a vehicle is at the pump |
| Event feed | Live events; click one to fly to where it happened |
| Vehicle panel | Fuel, driver, recent days; pick a day to replay its trips on the map |
| Status pill | Appears if the socket drops or the newest reading lags by more than 2 minutes |

## Configuration

Set by the bundle (`resources/fleet.yml`), not by an `app.yaml`:

| Variable | Value |
| --- | --- |
| `FLEET_SCHEMA` | `<catalog>.<schema>`, required |
| `DATABRICKS_WAREHOUSE_ID` | From the app's `sql-warehouse` resource, required |
| `LAKEBASE_INSTANCE`, `LAKEBASE_DB` | Lakebase instance and database (`databricks_postgres`) |
| `LAKEBASE_STATEMENT_TIMEOUT_MS` | Optional, default 5000 |

The app service principal gets `SELECT` on the Delta schema (bundle grant) and on the Lakebase `fleet` schema
(granted by the Lakebase load).

## Local development

```sh
cd app && python -m venv .venv && .venv/bin/pip install -r requirements.txt
DATABRICKS_CONFIG_PROFILE=<profile> FLEET_SCHEMA=<catalog>.fleet \
  DATABRICKS_WAREHOUSE_ID=<id> LAKEBASE_INSTANCE=fleet-lakebase \
  .venv/bin/uvicorn backend.main:app --port 8000
cd web && npm ci && npm run dev          # http://localhost:5173, proxies /api to :8000
```

Tests: `python -m unittest backend.test_history backend.test_live` and `cd web && node --test tests/`.
