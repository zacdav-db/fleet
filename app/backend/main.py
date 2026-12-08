import asyncio
import struct
import threading
import time
import traceback
from concurrent.futures import ThreadPoolExecutor, TimeoutError as FutureTimeout
from datetime import date, datetime, timezone
from pathlib import Path
from typing import Annotated

import numpy as np
import orjson
from fastapi import FastAPI, HTTPException, Query, WebSocket, WebSocketDisconnect
from fastapi.encoders import jsonable_encoder
from fastapi.responses import ORJSONResponse, Response
from fastapi.staticfiles import StaticFiles

from .db import CATALOG_SCHEMA as S, config_errors, lakebase, warehouse

STATE_CODES = {"driving": 0, "idling": 1, "parked": 2}
LIVE_POLL_S = 2.0
DELTA_POLL_S = 5.0
# A poll that has not returned after this long is abandoned (its worker may stay stuck) so the loop keeps going.
POLL_TIMEOUT_S = 45.0
MAX_TRACK_MS = 12 * 3600 * 1000
FUEL_EVENTS = ("refuel_start", "refuel")
FUEL_STATE_KEEP_MS = 60 * 60 * 1000

# Pollers run their queries here so one hung connection cannot freeze the live map.
_poll_pool = ThreadPoolExecutor(max_workers=4, thread_name_prefix="poll")


def bounded(fn, *args, timeout=POLL_TIMEOUT_S):
    return _poll_pool.submit(fn, *args).result(timeout=timeout)


def missing_table(e: BaseException) -> bool:
    """True when Delta or Lakebase tables have not been created yet (fleet-generate has not loaded data)."""
    text = f"{type(e).__name__}: {e}"
    return "TABLE_OR_VIEW_NOT_FOUND" in text or "UndefinedTable" in text


_quiet_until: dict[str, float] = {}


def log_error(where: str, e: BaseException):
    if missing_table(e):
        # Expected before the first fleet-generate run: one short line a minute instead of a traceback every poll.
        if time.time() >= _quiet_until.get(where, 0):
            _quiet_until[where] = time.time() + 60
            print(f"{where}: fleet tables not loaded yet ({str(e).splitlines()[0][:160]})")
        return
    print(f"{where}: {type(e).__name__}: {e}")
    traceback.print_exc()

app = FastAPI(default_response_class=ORJSONResponse)


def rows(table) -> list[dict]:
    return table.to_pylist()


def ms(v: int) -> datetime:
    return datetime.fromtimestamp(v / 1000, tz=timezone.utc)


def json_body(data) -> bytes:
    return orjson.dumps(jsonable_encoder(data), option=orjson.OPT_NON_STR_KEYS | orjson.OPT_SERIALIZE_NUMPY)


class TTLCache:
    def __init__(self, ttl: float, max_items: int = 2048):
        self.ttl, self.max_items, self._d = ttl, max_items, {}

    def get(self, key, fn):
        hit = self._d.get(key)
        if hit and time.time() - hit[0] < self.ttl:
            return hit[1]
        val = fn()
        if len(self._d) >= self.max_items:
            self._d.pop(next(iter(self._d)))
        self._d[key] = (time.time(), val)
        return val


cache = TTLCache(ttl=300)


class LiveFeed:
    """One poller for all clients; snapshots are pre-encoded binary frames."""

    def __init__(self):
        self.frame: bytes = b""
        self.version = 0
        self.source = "none"
        self.vehicles = 0
        self.sim_ts_ms: float | None = None
        self.last_ok: float | None = None
        self.last_error: str | None = None
        self.cond = asyncio.Condition()
        self.loop: asyncio.AbstractEventLoop | None = None

    def _query(self):
        if lakebase.available:
            try:
                cols, data = lakebase.fetch(
                    "select vehicle_id, extract(epoch from ts)*1000, lat, lon, speed_kmh, heading_deg, fuel_pct, state "
                    "from fleet.live_position order by vehicle_id"
                )
                if data:
                    self.source = "lakebase"
                    return data
            except Exception as e:
                if not missing_table(e):
                    print(f"lakebase live read failed: {type(e).__name__}: {e}")
        # Bounded to recent readings (parked vehicles heartbeat every 5 min) so the fallback never scans history.
        t = warehouse.arrow(
            f"""SELECT vehicle_id, unix_millis(max(ts)) AS ts_ms,
                  max_by(lat, ts), max_by(lon, ts), max_by(speed_kmh, ts),
                  max_by(heading_deg, ts), max_by(fuel_pct, ts), max_by(state, ts)
                FROM {S}.telemetry
                WHERE ts >= current_timestamp() - INTERVAL 30 MINUTES
                GROUP BY vehicle_id ORDER BY vehicle_id"""
        )
        self.source = "delta"
        return [tuple(r.values()) for r in t.to_pylist()]

    @staticmethod
    def encode(data) -> bytes:
        n = len(data)
        cols = list(zip(*data)) if n else [[]] * 8
        ids = np.asarray(cols[0], dtype=np.uint32)
        ts = np.asarray(cols[1], dtype=np.float64)
        lat = np.asarray(cols[2], dtype=np.float64)
        lon = np.asarray(cols[3], dtype=np.float64)
        f32 = [np.asarray(c, dtype=np.float32) for c in cols[4:7]]
        st = np.asarray([STATE_CODES.get(s, 2) for s in cols[7]], dtype=np.uint8)
        # Header: vehicle count, layout version, server wall clock (ms). Clients compute feed lag from it.
        header = struct.pack("<II d", n, 1, time.time() * 1000)
        return b"".join([header, ts.tobytes(), lat.tobytes(), lon.tobytes(), ids.tobytes(),
                         *(a.tobytes() for a in f32), st.tobytes()])

    def poll(self):
        lakebase.ensure_started()
        data = bounded(self._query)
        if not data:
            # Keep the last good frame rather than wiping the map when the feed is briefly empty.
            raise RuntimeError(f"no live positions from {self.source}")
        frame = self.encode(data)
        self.vehicles = len(data)
        self.sim_ts_ms = float(max(float(r[1]) for r in data))
        self.last_ok = time.time()
        self.last_error = None
        if frame != self.frame:
            self.frame = frame
            if self.loop:
                asyncio.run_coroutine_threadsafe(self._publish(), self.loop)

    def run(self):
        while True:
            t0 = time.time()
            try:
                self.poll()
            except FutureTimeout:
                self.last_error = f"live poll timed out after {POLL_TIMEOUT_S:.0f}s"
                print(self.last_error)
            except Exception as e:
                self.last_error = f"{type(e).__name__}: {e}"
                log_error("live poll failed", e)
            except BaseException as e:  # never let the poller thread die silently
                log_error("live poll aborted", e)
            interval = LIVE_POLL_S if self.source == "lakebase" else DELTA_POLL_S
            time.sleep(max(0.5, interval - (time.time() - t0)))

    def health(self, now: float) -> dict:
        return {
            "live_source": self.source,
            "frame_version": self.version,
            "vehicles": self.vehicles,
            "sim_lag_s": None if self.sim_ts_ms is None else round(now - self.sim_ts_ms / 1000, 1),
            "last_poll_age_s": None if self.last_ok is None else round(now - self.last_ok, 1),
            "live_error": self.last_error,
        }

    async def _publish(self):
        async with self.cond:
            self.version += 1
            self.cond.notify_all()


live = LiveFeed()


class EventFeed:
    """Tails fleet.live_events in Lakebase and fans new rows out to all clients.

    It also keeps the latest refuel_start/refuel event per vehicle, so clients can show who is refuelling even
    when the start event has scrolled out of the recent-events window.
    """

    COLS = "vehicle_id, (extract(epoch from ts)*1000)::float8 as ts_ms, event_type, lat, lon, value, detail, fuel_station_name"
    KEEP = 200

    def __init__(self):
        self.recent: list[dict] = []
        self.fuel: dict[int, dict] = {}
        self.snapshot = b"[]"
        self.initial_message = '{"events":[],"fuel":[]}'
        self.append_message = '{"events":[],"fuel":[],"append":true}'
        self.version = 0
        self.cond = asyncio.Condition()
        self.loop: asyncio.AbstractEventLoop | None = None
        self.last_ts: datetime | None = None
        self.last_ok: float | None = None
        self.last_error: str | None = None

    def _fetch(self):
        fuel = []
        if self.last_ts is None:
            cols, data = lakebase.fetch(
                f"select {self.COLS}, ts from fleet.live_events order by ts desc limit {self.KEEP}")
            data = data[::-1]
            fcols, fdata = lakebase.fetch(
                f"select distinct on (vehicle_id) {self.COLS} from fleet.live_events "
                "where event_type = any(%s) "
                "and ts > (select max(ts) from fleet.live_events) - interval '60 minutes' "
                "order by vehicle_id, ts desc", (list(FUEL_EVENTS),))
            fuel = [dict(zip(fcols, r)) for r in fdata]
        else:
            cols, data = lakebase.fetch(
                f"select {self.COLS}, ts from fleet.live_events where ts > %s order by ts limit 1000",
                (self.last_ts,))
        if data:
            self.last_ts = data[-1][-1]
        return [dict(zip(cols[:-1], r[:-1])) for r in data], fuel

    def _track_fuel(self, rows: list[dict]) -> list[dict]:
        changed = {}
        for r in rows:
            if r["event_type"] not in FUEL_EVENTS:
                continue
            prev = self.fuel.get(r["vehicle_id"])
            if prev is None or r["ts_ms"] >= prev["ts_ms"]:
                self.fuel[r["vehicle_id"]] = changed[r["vehicle_id"]] = r
        if self.fuel:
            newest = max(r["ts_ms"] for r in self.fuel.values())
            self.fuel = {k: v for k, v in self.fuel.items() if newest - v["ts_ms"] < FUEL_STATE_KEEP_MS}
        return list(changed.values())

    def poll(self):
        lakebase.ensure_started()
        if not lakebase.available:
            return
        new, fuel = bounded(self._fetch)
        self.last_ok = time.time()
        self.last_error = None
        first = self.version == 0
        changed = self._track_fuel(fuel + new)
        if (new or changed or first) and self.loop:
            self.recent = (self.recent + new)[-self.KEEP:]
            asyncio.run_coroutine_threadsafe(self._publish(self.recent, changed), self.loop)

    def run(self):
        while True:
            try:
                self.poll()
            except FutureTimeout:
                self.last_error = f"event poll timed out after {POLL_TIMEOUT_S:.0f}s"
                print(self.last_error)
            except Exception as e:
                self.last_error = f"{type(e).__name__}: {e}"
                log_error("event poll failed", e)
            except BaseException as e:  # never let the poller thread die silently
                log_error("event poll aborted", e)
            time.sleep(LIVE_POLL_S)

    async def _publish(self, recent, changed):
        snapshot = orjson.dumps(recent)
        fuel = orjson.dumps(list(self.fuel.values())).decode()
        initial = '{"events":' + snapshot.decode() + ',"fuel":' + fuel + '}'
        append = ('{"events":' + orjson.dumps(recent[-50:]).decode() + ',"fuel":' + orjson.dumps(changed).decode()
                  + ',"append":true}')
        async with self.cond:
            self.snapshot = snapshot
            self.initial_message = initial
            self.append_message = append
            self.version += 1
            self.cond.notify_all()


events_feed = EventFeed()


@app.on_event("startup")
async def startup():
    if errors := config_errors():
        raise RuntimeError("fleet app is misconfigured: " + "; ".join(errors))
    live.loop = events_feed.loop = asyncio.get_running_loop()
    await asyncio.to_thread(lakebase.start)
    threading.Thread(target=live.run, name="live-feed", daemon=True).start()
    threading.Thread(target=events_feed.run, name="event-feed", daemon=True).start()


@app.get("/api/health")
def health():
    now = time.time()
    return {
        "lakebase": lakebase.available,
        "lakebase_error": lakebase.last_error,
        **live.health(now),
        "events_last_poll_age_s": None if events_feed.last_ok is None else round(now - events_feed.last_ok, 1),
        "events_error": events_feed.last_error,
    }


@app.get("/api/live")
def live_snapshot():
    return Response(live.frame, media_type="application/octet-stream")


@app.get("/api/events/recent")
def recent_events():
    return Response(events_feed.snapshot, media_type="application/json")


@app.websocket("/api/events/ws")
async def events_ws(ws: WebSocket):
    await ws.accept()
    try:
        sent = events_feed.version
        await ws.send_text(events_feed.initial_message)
        while True:
            async with events_feed.cond:
                await events_feed.cond.wait_for(lambda: events_feed.version != sent)
            sent = events_feed.version
            await ws.send_text(events_feed.append_message)
    except WebSocketDisconnect:
        pass


@app.websocket("/api/live/ws")
async def live_ws(ws: WebSocket):
    await ws.accept()
    seen = -1
    try:
        while True:
            if live.version != seen and live.frame:
                seen = live.version
                await ws.send_bytes(live.frame)
            async with live.cond:
                await live.cond.wait_for(lambda: live.version != seen)
    except WebSocketDisconnect:
        pass


@app.get("/api/fleet")
def fleet():
    def load():
        v = rows(warehouse.arrow(f"""
            SELECT v.vehicle_id, v.vehicle_type, v.rego, v.make, v.model, v.model_year, v.fuel_type, v.tank_l,
                   v.depot_id, d.name AS depot, d.state, d.timezone, dr.name AS driver
            FROM {S}.vehicles v JOIN {S}.depots d USING (depot_id)
            LEFT JOIN {S}.drivers dr ON dr.driver_id = v.driver_id ORDER BY v.vehicle_id"""))
        d = rows(warehouse.arrow(f"SELECT * FROM {S}.depots ORDER BY depot_id"))
        return json_body({"vehicles": v, "depots": d})
    try:
        return Response(cache.get("fleet", load), media_type="application/json")
    except Exception as e:
        if missing_table(e):
            raise HTTPException(503, "Fleet data has not been generated yet. Run the fleet-generate job.") from None
        raise


def history_response(key, hot, delta):
    def load():
        if lakebase.available:
            try:
                _, coverage = lakebase.fetch("SELECT trips_from, trips_to, daily_from FROM fleet.history_coverage WHERE id")
                if coverage:
                    data = hot(*coverage[0])
                    if data is not None:
                        return json_body(data)
            except Exception as e:
                print(f"lakebase read failed ({key}): {e}")
        return json_body(delta())
    return Response(cache.get(key, load), media_type="application/json")


def lakebase_rows(query, params):
    cols, data = lakebase.fetch(query, params)
    return [dict(zip(cols, r)) for r in data]


@app.get("/api/vehicles/{vid}/daily")
def vehicle_daily(vid: int, frm: Annotated[date | None, Query(alias="from")] = None):
    q = "SELECT local_date, km, drive_hours, idle_hours, parked_hours, fuel_used_l, event_count, first_ts, last_ts"
    pg_where = "vehicle_id = %s" + (" AND local_date >= %s" if frm is not None else "")
    pg_params = (vid, frm) if frm is not None else (vid,)
    delta_where = "vehicle_id = :vid" + (" AND local_date >= :a" if frm is not None else "")
    delta_params = {"vid": vid, "a": frm} if frm is not None else {"vid": vid}

    def hot(_trips_from, _trips_to, daily_from):
        if daily_from is not None and (frm is None or frm < daily_from):
            return None
        return lakebase_rows(f"{q} FROM fleet.vehicle_daily WHERE {pg_where} ORDER BY local_date", pg_params)

    return history_response(f"daily:{vid}:{frm}", hot, lambda: rows(warehouse.arrow(
        f"{q} FROM {S}.vehicle_daily WHERE {delta_where} ORDER BY local_date", delta_params)))


def window(frm: int, to: int, cap: int | None = None):
    if to <= frm:
        raise HTTPException(400, "to must be after from")
    if cap and to - frm > cap:
        raise HTTPException(400, f"window too large (max {cap // 3600000} h)")
    return ms(frm), ms(to)


@app.get("/api/vehicles/{vid}/trips")
def vehicle_trips(vid: int, frm: int = Query(alias="from"), to: int = Query()):
    a, b = window(frm, to)
    cols = ("t.trip_id, t.start_ts, t.end_ts, t.distance_km, t.fuel_used_l, t.origin_stop_id, "
            "o.name AS origin, t.destination_stop_id, ds.name AS destination")
    joins = "LEFT JOIN {s}.stops o ON o.stop_id = t.origin_stop_id " \
            "LEFT JOIN {s}.stops ds ON ds.stop_id = t.destination_stop_id"
    params = {"vid": vid, "a": a, "b": b}

    def hot(trips_from, trips_to, _daily_from):
        if a < trips_from or b > trips_to:
            return None
        trips = lakebase_rows(
            f"SELECT {cols} FROM fleet.trips t {joins.format(s='fleet')} "
            "WHERE t.vehicle_id = %s AND t.start_ts < %s AND t.end_ts > %s ORDER BY t.start_ts", (vid, b, a))
        if not trips:
            return trips
        paths = {r["trip_id"]: r for r in rows(warehouse.arrow(
            f"SELECT trip_id, polyline, point_ts_ms FROM {S}.trip_paths "
            "WHERE vehicle_id = :vid AND start_ts < :b AND end_ts > :a", params))}
        for trip in trips:
            path = paths.get(trip["trip_id"], {})
            trip.update(polyline=path.get("polyline"), point_ts_ms=path.get("point_ts_ms"))
        return trips

    return history_response(f"trips:{vid}:{frm}:{to}", hot, lambda: rows(warehouse.arrow(
        f"SELECT {cols}, p.polyline, p.point_ts_ms FROM {S}.trips t "
        f"LEFT JOIN {S}.trip_paths p USING (trip_id) {joins.format(s=S)} "
        "WHERE t.vehicle_id = :vid AND t.start_ts < :b AND t.end_ts > :a ORDER BY t.start_ts", params)))


@app.get("/api/vehicles/{vid}/events")
def vehicle_events(vid: int, frm: int = Query(alias="from"), to: int = Query()):
    a, b = window(frm, to)
    return cache.get(f"events:{vid}:{frm}:{to}", lambda: rows(warehouse.arrow(
        f"""SELECT ts, event_type, lat, lon, value, detail, fuel_station_name, fuel_station_brand
            FROM {S}.events WHERE vehicle_id = :vid AND ts >= :a AND ts < :b ORDER BY ts LIMIT 5000""",
        {"vid": vid, "a": a, "b": b})))


@app.get("/api/vehicles/{vid}/maintenance")
def vehicle_maintenance(vid: int):
    return cache.get(f"maint:{vid}", lambda: rows(warehouse.arrow(
        f"SELECT ts, odometer_km, maintenance_type, description, downtime_s FROM {S}.maintenance "
        "WHERE vehicle_id = :vid ORDER BY ts DESC", {"vid": vid})))


@app.get("/api/vehicles/{vid}/track")
def vehicle_track(vid: int, frm: int = Query(alias="from"), to: int = Query()):
    """Full 5 s telemetry for a window as packed float64 columns: ts_ms, lat, lon, speed."""
    a, b = window(frm, to, MAX_TRACK_MS)

    def load():
        t = warehouse.arrow(
            f"""SELECT unix_millis(ts) AS ts_ms, lat, lon, CAST(speed_kmh AS DOUBLE) AS speed
                FROM {S}.telemetry WHERE vehicle_id = :vid AND ts >= :a AND ts < :b ORDER BY ts""",
            {"vid": vid, "a": a, "b": b})
        n = t.num_rows
        cols = [np.asarray(t.column(i).to_numpy(zero_copy_only=False), dtype=np.float64) for i in range(4)]
        return struct.pack("<II", n, 0) + b"".join(c.tobytes() for c in cols)
    return Response(cache.get(f"track:{vid}:{frm}:{to}", load), media_type="application/octet-stream")


dist = Path(__file__).resolve().parent.parent / "web" / "dist"
if dist.exists():
    app.mount("/", StaticFiles(directory=dist, html=True), name="web")
