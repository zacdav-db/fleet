"""Run ``fleetsim --live`` against local OSRM and write every tick to Lakebase and to Delta (via Zerobus).

Each frame from the simulator's stdout is written to both sinks before it is acknowledged on stdin. Lakebase
reconnects with a fresh OAuth token and Zerobus recreates failed streams; a sink down for --max-sink-outage
seconds raises. The watchdog exits 3 after --stall-timeout seconds without progress and 4 if an osrm-routed
process dies, so the continuous job restarts from the last checkpoint instead of hanging.
"""

import argparse
import os
import platform
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from collections import Counter
from contextlib import ExitStack, suppress
from pathlib import Path
from time import perf_counter
from uuid import uuid4

import psutil
import pyarrow as pa

# Resolved from this module so it also works when pipeline/live.py imports it (serverless entry files
# run without __file__).
PIPELINE = Path(__file__).resolve().parent
REPO_ROOT = PIPELINE.parent
if str(PIPELINE) not in sys.path:
    sys.path.insert(0, str(PIPELINE))

POSITION_COLUMNS = ("vehicle_id", "ts", "lat", "lon", "speed_kmh", "heading_deg",
                    "fuel_pct", "state", "road_name", "trip_id")
EVENT_COLUMNS = ("ts", "vehicle_id", "trip_id", "event_type", "lat", "lon", "value", "detail",
                 "fuel_station_id", "fuel_station_name", "fuel_station_brand")
UPSERT = f"""INSERT INTO fleet.live_position ({', '.join(POSITION_COLUMNS)})
VALUES ({', '.join(['%s'] * len(POSITION_COLUMNS))})
ON CONFLICT (vehicle_id) DO UPDATE SET {', '.join(f'{c} = EXCLUDED.{c}' for c in POSITION_COLUMNS[1:])}
WHERE EXCLUDED.ts > fleet.live_position.ts"""
INSERT_EVENTS = f"""INSERT INTO fleet.live_events ({', '.join(EVENT_COLUMNS)})
VALUES ({', '.join(['%s'] * len(EVENT_COLUMNS))})"""
PRUNE_EVENTS = "DELETE FROM fleet.live_events WHERE ts < to_timestamp(%s) - interval '168 hours'"
MAX_BACKOFF_S = 30.0


def log(message):
    print(f"[{time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())}] {message}", flush=True)


def read_exact(stream, size):
    data = stream.read(size)
    if len(data) != size:
        raise EOFError("incomplete fleet simulator output")
    return data


def frames(stream):
    """Yield (is_live, end_ts, telemetry, events): a flag byte, an i64 end ts, then two length-prefixed
    Arrow IPC streams."""
    while flag := stream.read(1):
        if flag not in (b"\x00", b"\x01"):
            raise ValueError("invalid fleet simulator frame flag")
        end, = struct.unpack("<q", read_exact(stream, 8))
        batches = []
        for _ in range(2):
            size, = struct.unpack("<I", read_exact(stream, 4))
            with pa.ipc.open_stream(read_exact(stream, size)) as reader:
                batches.append(reader.read_next_batch())
        telemetry, events = batches
        for name in ("speed_limit_kmh", "engine_rpm"):  # Delta columns are SMALLINT
            i = telemetry.schema.get_field_index(name)
            telemetry = telemetry.set_column(i, telemetry.schema.field(i).with_type(pa.int16()),
                                             telemetry.column(i).cast(pa.int16()))
        yield flag == b"\x01", end, telemetry, events


def rows(batch, columns):
    table = batch.select(columns)
    return zip(*(column.to_pylist() for column in table.columns))


def nullable(batch):
    """Zerobus streams are created against the (all-nullable) Delta table schema."""
    schema = pa.schema([field.with_nullable(True) for field in batch.schema], metadata=batch.schema.metadata)
    return pa.RecordBatch.from_arrays(batch.columns, schema=schema)


class Progress:
    """The last time the runner moved forward (a frame step or a sink retry); read by the watchdog."""

    def __init__(self):
        self.lock = threading.Lock()
        self.at = time.monotonic()
        self.phase, self.end, self.frames, self.retries = "starting", None, 0, 0

    def touch(self, phase, end=None, frame=False, retry=False):
        with self.lock:
            self.at, self.phase = time.monotonic(), phase
            self.end = self.end if end is None else end
            self.frames += frame
            self.retries += retry

    def snapshot(self):
        with self.lock:
            return time.monotonic() - self.at, self.phase, self.end, self.frames, self.retries


def osrm_process(port):
    """The osrm-routed child process serving ``port``."""
    for child in psutil.Process().children(recursive=True):
        with suppress(psutil.Error, ValueError, IndexError):
            cmd = child.cmdline()
            if any(part.endswith("osrm-routed") for part in cmd) and cmd[cmd.index("--port") + 1] == str(port):
                return child
    raise RuntimeError(f"no osrm-routed child process on port {port}")


def exited(process):
    with suppress(psutil.NoSuchProcess):
        return not process.is_running() or process.status() == psutil.STATUS_ZOMBIE
    return True


def start_watchdog(progress, stall_timeout, startup_grace, osrm):
    """Exit 4 if an OSRM server dies, exit 3 if nothing progresses; kills children so ports free up."""

    def bail(message, code):
        log(f"WATCHDOG: {message}. Exiting for restart.")
        traceback.print_stack(sys._current_frames().get(threading.main_thread().ident), file=sys.stdout)
        sys.stdout.flush()
        for child in psutil.Process().children(recursive=True):
            with suppress(psutil.Error):
                child.kill()
        os._exit(code)

    def watch():
        while True:
            time.sleep(5)
            for name, process in osrm.items():
                if exited(process):
                    bail(f"osrm-routed ({name}, pid {process.pid}) exited", 4)
            idle, phase, end, frames_seen, retries = progress.snapshot()
            limit = startup_grace if frames_seen == 0 else stall_timeout
            if idle >= limit:
                lag = f"{time.time() - end:.0f}s" if end is not None else "n/a"
                bail(f"no progress for {idle:.0f}s (limit {limit}s) in phase '{phase}'; "
                     f"last frame end={end} lag={lag} frames={frames_seen} sink retries={retries}", 3)

    threading.Thread(target=watch, name="watchdog", daemon=True).start()


class Backoff:
    """Bounded exponential backoff that gives up after a continuous outage."""

    def __init__(self, what, max_outage, progress):
        self.what, self.max_outage, self.progress = what, max_outage, progress
        self.started, self.delay = None, 1.0

    def failed(self, error):
        now = time.monotonic()
        self.started = self.started or now
        outage = now - self.started
        if outage >= self.max_outage:
            raise RuntimeError(f"{self.what} unavailable for {outage:.0f}s; giving up") from error
        log(f"{self.what} error ({type(error).__name__}: {error}); retrying in {self.delay:.0f}s "
            f"(outage {outage:.0f}s of {self.max_outage}s)")
        self.progress.touch(f"{self.what} retry", retry=True)
        time.sleep(self.delay)
        self.delay = min(self.delay * 2, MAX_BACKOFF_S)

    def ok(self):
        if self.started is not None:
            log(f"{self.what} recovered after {time.monotonic() - self.started:.0f}s")
        self.started, self.delay = None, 1.0


class LakebaseSink:
    """Upserts latest positions and appends events in one transaction per frame."""

    def __init__(self, workspace, args, progress):
        self.workspace, self.instance, self.dbname = workspace, args.instance, args.dbname
        self.host = args.lakebase_host or workspace.database.get_database_instance(args.instance).read_write_dns
        # A service principal's user_name is its application ID, which is also its Postgres role.
        self.user = args.lakebase_user or workspace.current_user.me().user_name or workspace.config.client_id
        self.backoff = Backoff("Lakebase", args.max_sink_outage, progress)
        self.conn = None
        self.last_prune_hour = None
        log(f"Lakebase sink: instance={self.instance} host={self.host} user={self.user} db={self.dbname}")

    def connect(self):
        import psycopg

        self.close()
        token = self.workspace.database.generate_database_credential(  # tokens expire after an hour
            instance_names=[self.instance], request_id=str(uuid4())).token
        self.conn = psycopg.connect(
            host=self.host, dbname=self.dbname, user=self.user, password=token,
            sslmode="require", connect_timeout=10, autocommit=True,
            keepalives=1, keepalives_idle=30, keepalives_interval=10, keepalives_count=3,
            tcp_user_timeout=60_000, options="-c statement_timeout=15000", application_name="fleet-live-runner")

    def close(self):
        if self.conn is not None:
            with suppress(Exception):
                self.conn.close()
        self.conn = None

    def _run(self, work):
        import psycopg

        while True:
            try:
                if self.conn is None or self.conn.closed:
                    self.connect()
                result = work(self.conn)
                self.backoff.ok()
                return result
            except (psycopg.OperationalError, psycopg.InterfaceError, TimeoutError, OSError) as error:
                self.close()
                self.backoff.failed(error)
            except psycopg.Error:
                raise
            except Exception as error:  # SDK credential or instance lookup failures while reconnecting
                if self.conn is not None and not self.conn.closed:
                    raise
                self.close()
                self.backoff.failed(error)

    def write(self, end, telemetry, events):
        """Returns the write latency in ms, or None when there was nothing to write."""
        hour = end // 3600
        prune = self.last_prune_hour != hour
        if not (telemetry.num_rows or events.num_rows or prune):
            return None
        latest = list({row[0]: row for row in rows(telemetry, POSITION_COLUMNS)}.values())
        event_rows = list(rows(events, EVENT_COLUMNS))

        def work(conn):
            started = perf_counter()
            with conn.transaction(), conn.cursor() as cursor:
                if latest:
                    cursor.executemany(UPSERT, latest)
                if event_rows:
                    cursor.executemany(INSERT_EVENTS, event_rows)
                if prune:
                    cursor.execute(PRUNE_EVENTS, (end,))
            return (perf_counter() - started) * 1000

        latency = self._run(work)
        self.last_prune_hour = hour
        return latency


class ZerobusSink:
    """Streams telemetry and events into the Delta tables as the ingest service principal."""

    def __init__(self, workspace, args, progress):
        from zerobus.sdk.sync import ZerobusSdk

        if args.job_secret_scope:
            secret = lambda key: workspace.dbutils.secrets.get(args.job_secret_scope, key)  # noqa: E731
        else:
            secret = os.environ.__getitem__
        self.client_id, self.client_secret = secret("FLEET_SP_CLIENT_ID"), secret("FLEET_SP_CLIENT_SECRET")
        self.sdk = ZerobusSdk(args.zerobus_endpoint, workspace.config.host)
        self.prefix = args.table_prefix
        self.streams = {}
        self.backoff = Backoff("Zerobus", args.max_sink_outage, progress)
        log(f"Zerobus sink: endpoint={args.zerobus_endpoint} tables={self.prefix}.telemetry, {self.prefix}.events")

    def _stream(self, table, schema):
        if table not in self.streams:
            self.streams[table] = self.sdk.create_arrow_stream(
                f"{self.prefix}.{table}", schema, self.client_id, self.client_secret)
        return self.streams[table]

    def _drop(self, table):
        if (stream := self.streams.pop(table, None)) is not None:
            with suppress(Exception):
                stream.close()

    def close(self):
        for table in list(self.streams):
            self._drop(table)

    def write(self, telemetry, events):
        for table, batch in (("telemetry", telemetry), ("events", events)):
            if batch.num_rows:
                self._send(table, nullable(batch))

    def _send(self, table, batch):
        """Ingest and wait for the ack; on failure recreate the stream and resend until the outage budget ends."""
        while True:
            try:
                stream = self._stream(table, batch.schema)
                stream.wait_for_offset(stream.ingest_batch(batch))
                self.backoff.ok()
                return
            except Exception as error:
                self._drop(table)
                self.backoff.failed(error)


class Sinks:
    def __init__(self, args, stack, progress):
        from databricks.sdk import WorkspaceClient

        workspace = WorkspaceClient(auth_type="runtime") if args.job_secret_scope else WorkspaceClient()
        self.zerobus = None
        try:
            self.zerobus = ZerobusSink(workspace, args, progress)
            stack.callback(self.zerobus.close)
        except Exception as error:
            if not args.allow_missing_zerobus:
                raise
            log(f"WARNING: Zerobus ingest disabled ({type(error).__name__}: {error}); live telemetry/events go to "
                f"Lakebase only. Run scripts/bootstrap_ingest_sp.sh and set ingest_sp_application_id to enable it.")
        self.lakebase = LakebaseSink(workspace, args, progress)
        stack.callback(self.lakebase.close)


class Metrics:
    """Steady-state throughput, lag and Lakebase latency, printed every --report-interval seconds."""

    def __init__(self, metrics_file):
        self.metrics_file = metrics_file
        self.reset()

    def reset(self):
        self.started = perf_counter()
        self.telemetry = self.events = 0
        self.by_type, self.timings = Counter(), []

    def add(self, telemetry, events, latency):
        self.telemetry += telemetry.num_rows
        self.events += events.num_rows
        self.by_type.update(events.column("event_type").to_pylist())
        if latency is not None:
            self.timings.append(latency)

    def report(self, last_end, retries):
        elapsed = perf_counter() - self.started
        lines = [f"Steady state: {elapsed:.2f}s, telemetry {self.telemetry:,} ({self.telemetry / elapsed:.2f} rows/s), "
                 f"events {self.events:,} ({self.events / elapsed:.2f} rows/s)"]
        if last_end is not None:
            lines.append(f"Lag: {time.time() - last_end:.1f}s behind wall clock (latest frame end {last_end}); "
                         f"sink retries so far {retries}")
        if self.timings:
            t = self.timings
            p95 = statistics.quantiles(t, n=100, method="inclusive")[94] if len(t) > 1 else t[0]
            lines.append(f"Lakebase write: p50 {statistics.median(t):.2f} ms, p95 {p95:.2f} ms, n={len(t)}")
        lines.append(f"Live events by type: {dict(sorted(self.by_type.items()))}")
        text = "\n".join(lines)
        print(text, flush=True)
        if self.metrics_file:
            self.metrics_file.write_text(text + "\n", encoding="utf-8")
        self.reset()


def monitor(args, process, sink, progress):
    """Write each frame to both sinks, then acknowledge it so the simulator advances."""
    started = perf_counter()
    catchup = Counter()
    metrics = None
    last_end = None
    progress.touch("waiting for first frame")
    for live, end, telemetry, events in frames(process.stdout):
        progress.touch("frame received", end)
        if live and metrics is None:
            log(f"Catch-up: {perf_counter() - started:.3f}s, {catchup['telemetry']:,} telemetry, "
                f"{catchup['events']:,} events")
            metrics = Metrics(args.metrics_file)
        if sink.zerobus is not None:
            progress.touch("zerobus write", end)
            sink.zerobus.write(telemetry, events)
        progress.touch("lakebase write", end)
        latency = sink.lakebase.write(end, telemetry, events)
        if live:
            metrics.add(telemetry, events, latency)
        else:
            catchup.update(telemetry=telemetry.num_rows, events=events.num_rows)
        progress.touch("acknowledging", end)
        process.stdin.write(f"{end}\n".encode())
        process.stdin.flush()
        last_end = end
        progress.touch("waiting for next frame", end, frame=True)
        if live and args.report_interval and perf_counter() - metrics.started >= args.report_interval:
            metrics.report(last_end, progress.retries)
    progress.touch("simulator exited", last_end)
    if process.wait():
        raise RuntimeError(f"fleet simulator exited with status {process.returncode}")
    if metrics is not None and (not args.report_interval or metrics.telemetry or metrics.events):
        metrics.report(last_end, progress.retries)


def local_root():
    """Per-user local working directory (serverless tasks can share a VM under different users)."""
    base = Path("/local_disk0") if os.access("/local_disk0", os.W_OK) else Path(tempfile.gettempdir())
    root = base / f"fleet-{os.getuid()}"
    root.mkdir(parents=True, exist_ok=True)
    return root


def start_osrm(args, stack):
    """Copy both graphs and the speed-limit index to local disk and serve them; returns fleetsim flags."""
    import osrm_local

    root = local_root()
    started = perf_counter()
    runtime = osrm_local.Runtime.ensure(root / "osrm-runtime", args.osrm_runtime_cache)
    urls, processes = {}, {}
    for name, graph in (("car", args.car_graph), ("truck", args.truck_graph)):
        local = osrm_local.copy_tree(graph, root / "osrm" / name)
        urls[name] = stack.enter_context(osrm_local.serve(runtime, local, threads=args.osrm_threads))
        processes[name] = osrm_process(int(urls[name].rsplit(":", 1)[1]))
    limits = root / args.speed_limits.name
    if not limits.exists() or limits.stat().st_size != args.speed_limits.stat().st_size:
        shutil.copyfile(args.speed_limits, limits)
    log(f"Local OSRM up in {perf_counter() - started:.0f}s; "
        + ", ".join(f"{name} pid {p.pid}" for name, p in processes.items()))
    return ["--osrm-url", urls["car"], "--truck-osrm-url", urls["truck"], "--speed-limits", str(limits)], processes


def parse_args(argv):
    p = argparse.ArgumentParser(prog="run_live.py", description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--snapshot", type=Path, required=True, help="Merged backfill snapshot")
    p.add_argument("--checkpoint", type=Path, required=True, help="Live checkpoint (resumed when present)")
    p.add_argument("--binary-cache-dir", type=Path, required=True, help="Where fleetsim-<arch>-<hash> is cached")
    p.add_argument("--source-dir", type=Path, default=REPO_ROOT / "sim", help="Crate to build a missing binary from")
    p.add_argument("--car-graph", type=Path, required=True, help="Car MLD graph directory")
    p.add_argument("--truck-graph", type=Path, required=True, help="Truck MLD graph directory")
    p.add_argument("--speed-limits", type=Path, required=True, help="Speed-limit index")
    p.add_argument("--osrm-runtime-cache", type=Path, required=True, help="Directory caching the unpacked OSRM image")
    p.add_argument("--osrm-threads", type=int, default=2, help="osrm-routed threads per server")
    p.add_argument("--workers", type=int, default=4)
    p.add_argument("--duration", type=int, help="Stop after this many seconds of live running")
    p.add_argument("--instance", default=os.environ.get("LAKEBASE_INSTANCE", "fleet-lakebase"))
    p.add_argument("--dbname", default=os.environ.get("LAKEBASE_DB", "databricks_postgres"))
    p.add_argument("--lakebase-host", help="Default: read_write_dns of --instance")
    p.add_argument("--lakebase-user", help="Default: the current user or service principal")
    p.add_argument("--zerobus-endpoint", required=True)
    p.add_argument("--table-prefix", default=os.environ.get("FLEET_SCHEMA"),
                   help="catalog.schema of the Delta telemetry/events tables (default env FLEET_SCHEMA)")
    p.add_argument("--job-secret-scope", help="Secret scope holding FLEET_SP_CLIENT_ID/FLEET_SP_CLIENT_SECRET")
    p.add_argument("--allow-missing-zerobus", action="store_true",
                   help="If the Zerobus credentials are unavailable, write to Lakebase only")
    p.add_argument("--report-interval", type=int, default=0, help="Print steady-state metrics every N seconds")
    p.add_argument("--metrics-file", type=Path, help="Also write the latest metrics here")
    p.add_argument("--stall-timeout", type=int, default=180, help="Exit 3 after this long without progress")
    p.add_argument("--startup-grace", type=int, default=900, help="Stall limit before the first frame")
    p.add_argument("--max-sink-outage", type=int, default=300, help="Give up after a sink fails this long")
    args = p.parse_args(argv)
    if not args.table_prefix or args.table_prefix.count(".") != 1:
        p.error("provide --table-prefix catalog.schema (or set FLEET_SCHEMA)")
    if args.report_interval < 0:
        p.error("--report-interval must be nonnegative")
    if args.stall_timeout <= 0 or args.max_sink_outage <= 0:
        p.error("--stall-timeout and --max-sink-outage must be positive")
    return args


def main(argv=None):
    """Entry point; pipeline/live.py passes ``argv`` instead of relying on sys.argv."""
    args = parse_args(argv)
    log(f"fleet live runner on {platform.machine()}")
    progress = Progress()
    with ExitStack() as stack:
        sink = Sinks(args, stack, progress)
        from ensure_fleetsim import ensure_binary

        binary = ensure_binary(args.binary_cache_dir, args.source_dir)
        route_flags, osrm = start_osrm(args, stack)
        command = [str(binary), "--live", "--snapshot", str(args.snapshot), "--checkpoint", str(args.checkpoint),
                   *route_flags, "--workers", str(args.workers)]
        if args.duration is not None:
            command += ["--duration", str(args.duration)]
        log(f"Starting {' '.join(command)}")
        process = stack.enter_context(subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE))
        progress.touch("simulator starting")
        start_watchdog(progress, args.stall_timeout, max(args.startup_grace, args.stall_timeout), osrm)
        try:
            monitor(args, process, sink, progress)
        finally:
            if process.poll() is None:
                process.terminate()


if __name__ == "__main__":
    main()
