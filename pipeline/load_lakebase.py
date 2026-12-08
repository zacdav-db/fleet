"""Replace the Lakebase serving copy (fleet.* in Postgres) from the Delta tables and the backfill shards.

Loads 30 days of trips, 7 days of events, all daily summaries (or the latest --daily-days), stops and each
vehicle's last position, in one transaction, and records the covered windows in fleet.history_coverage.
"""

import argparse
import json
from datetime import datetime, timedelta, timezone
from pathlib import Path
from time import perf_counter
from uuid import uuid4

import pyarrow.parquet as pq


UTC = timezone.utc
MAX_DATABASE_BYTES = 10_000_000_000
FALLBACK_DAILY_DAYS = 120
TABLES = {
    "vehicle_daily": """vehicle_id integer, local_date date, km double precision,
        drive_hours double precision, idle_hours double precision, parked_hours double precision,
        fuel_used_l double precision, event_count bigint, event_counts jsonb,
        first_ts timestamptz, last_ts timestamptz, PRIMARY KEY (vehicle_id, local_date)""",
    "trips": """trip_id bigint, run_id bigint, vehicle_id integer, driver_id integer,
        origin_stop_id integer, destination_stop_id integer, start_ts timestamptz,
        end_ts timestamptz, distance_km double precision, route_duration_s real, fuel_used_l real""",
    "stops": """stop_id integer, name text, lat double precision, lon double precision""",
    "live_position": """vehicle_id integer PRIMARY KEY, ts timestamptz,
        lat double precision, lon double precision, speed_kmh real, heading_deg real,
        fuel_pct real, state text, road_name text, trip_id bigint""",
    "live_events": """ts timestamptz, vehicle_id integer, trip_id bigint, event_type text,
        lat double precision, lon double precision, value real, detail text,
        fuel_station_id text, fuel_station_name text, fuel_station_brand text""",
}

DAILY_QUERY = """SELECT vehicle_id, local_date, km, drive_hours, idle_hours, parked_hours,
       fuel_used_l, event_count, to_json(event_counts) AS event_counts, first_ts, last_ts
FROM {schema}.vehicle_daily"""
EVENTS_QUERY = """SELECT e.ts, e.vehicle_id, e.trip_id, e.event_type, e.lat, e.lon,
       e.value, e.detail, e.fuel_station_id, e.fuel_station_name, e.fuel_station_brand
FROM {schema}.events e WHERE e.ts >= :cutoff AND e.ts < :as_of"""


def latest_positions(directories, vehicle_ids):
    """Last telemetry row per vehicle across the shard directories (newest date partition first)."""
    columns = [column.split()[0] for column in TABLES["live_position"].split(",")]
    vehicle_ids = set(vehicle_ids)
    latest = {}
    partitions = sorted((p for d in directories for p in (Path(d) / "telemetry").glob("date=*")),
                        key=lambda p: p.name, reverse=True)
    for partition in partitions:
        for path in sorted(partition.glob("*.parquet"), reverse=True):
            file = pq.ParquetFile(path)
            for group in reversed(range(file.num_row_groups)):
                batch = file.read_row_group(group, columns=columns)
                for row in reversed(batch.to_pylist()):
                    vehicle = row["vehicle_id"]
                    if vehicle not in latest or row["ts"] > latest[vehicle]["ts"]:
                        latest[vehicle] = row
        # Shards hold disjoint vehicles, so once every vehicle has a row, older dates cannot be newer.
        if latest.keys() >= vehicle_ids:
            return (latest[vehicle] for vehicle in sorted(vehicle_ids))
    raise ValueError(f"Missing telemetry for vehicles: {sorted(vehicle_ids - latest.keys())}")


def parquet_rows(path):
    for batch in pq.ParquetFile(path).iter_batches(batch_size=8192):
        yield from batch.to_pylist()


def delta_rows(cursor, query, params=None, *, timestamps=(), daily=False):
    from psycopg.types.json import Jsonb

    cursor.execute(query, params or {})
    while batch := cursor.fetchmany_arrow(8192):
        for row in batch.to_pylist():
            if daily:
                row["event_counts"] = Jsonb(json.loads(row["event_counts"]))
            for column in timestamps:
                if row[column] is not None and row[column].tzinfo is None:
                    row[column] = row[column].replace(tzinfo=UTC)
            yield row


def daily_rows(cursor, schema, cutoff=None):
    query = DAILY_QUERY.format(schema=schema)
    if cutoff is not None:
        query += " WHERE local_date >= :cutoff"
    return delta_rows(cursor, query, {"cutoff": cutoff} if cutoff is not None else None,
                      timestamps=("first_ts", "last_ts"), daily=True)


def copy_rows(cursor, table, rows):
    columns = [part.split()[0] for part in TABLES[table].split(",") if "(" not in part and ")" not in part]
    count = 0
    with cursor.copy(f"COPY fleet.{table} ({', '.join(columns)}) FROM STDIN") as copy:
        for row in rows:
            copy.write_row(tuple(row[name] for name in columns))
            count += 1
    if not count and table != "live_events":
        raise ValueError(f"Refusing to replace fleet.{table} with no rows")
    return count


def database_size(cursor):
    return cursor.execute("SELECT pg_database_size(current_database())").fetchone()[0]


def table_size(cursor, table):
    return cursor.execute("SELECT pg_total_relation_size(%s::regclass)", (f"fleet.{table}",)).fetchone()[0]


class SparkSource:
    """The cursor subset load() uses (execute, fetchmany_arrow, fetchone), backed by Spark SQL."""

    def __init__(self, spark):
        self.spark = spark
        self._batches = iter(())
        self._first = None

    def execute(self, query, params=None):
        table = self.spark.sql(query, args=params or None).toArrow()
        self._first = table.slice(0, 1).to_pylist()
        self._batches = iter(table.to_batches(max_chunksize=8192))

    def fetchmany_arrow(self, size=8192):
        import pyarrow as pa

        batch = next(self._batches, None)
        return pa.Table.from_batches([batch]) if batch is not None and batch.num_rows else None

    def fetchone(self):
        return tuple(self._first[0].values()) if self._first else None


def grant_reader(cursor, reader):
    from psycopg import sql

    role = sql.Identifier(reader)
    cursor.execute(sql.SQL("GRANT USAGE ON SCHEMA fleet TO {}").format(role))
    cursor.execute(sql.SQL("GRANT SELECT ON ALL TABLES IN SCHEMA fleet TO {}").format(role))
    cursor.execute(sql.SQL("ALTER DEFAULT PRIVILEGES IN SCHEMA fleet GRANT SELECT ON TABLES TO {}").format(role))


def load(pg, source, directories, vehicle_ids, schema, as_of, reader, daily_days):
    from psycopg.errors import DiskFull

    counts = {}
    started = perf_counter()
    with pg.transaction(), pg.cursor() as cursor:
        cursor.execute("CREATE SCHEMA IF NOT EXISTS fleet")
        for table, definition in TABLES.items():
            cursor.execute(f"CREATE TABLE IF NOT EXISTS fleet.{table} ({definition})")
        cursor.execute("CREATE INDEX IF NOT EXISTS trips_vehicle_start_idx ON fleet.trips (vehicle_id, start_ts)")
        cursor.execute("CREATE INDEX IF NOT EXISTS live_events_vehicle_ts_idx ON fleet.live_events (vehicle_id, ts)")
        cursor.execute("CREATE INDEX IF NOT EXISTS live_events_ts_idx ON fleet.live_events (ts)")
        cursor.execute("""CREATE TABLE IF NOT EXISTS fleet.history_coverage (
            id boolean PRIMARY KEY CHECK (id),
            trips_from timestamptz NOT NULL, trips_to timestamptz NOT NULL, daily_from date
        )""")
        if reader:
            grant_reader(cursor, reader)
        other_bytes = database_size(cursor) - sum(table_size(cursor, table) for table in TABLES)
        source.execute("SET TIME ZONE 'UTC'")
        trips_from = as_of - timedelta(days=30)
        cursor.execute("TRUNCATE " + ", ".join(f"fleet.{table}" for table in TABLES))
        rows_by_table = {
            "trips": delta_rows(source, f"SELECT * FROM {schema}.trips WHERE end_ts > :cutoff AND start_ts < :as_of",
                                {"cutoff": trips_from, "as_of": as_of}, timestamps=("start_ts", "end_ts")),
            "stops": parquet_rows(directories[0] / "stops.parquet"),
            "live_position": latest_positions(directories, vehicle_ids),
            "live_events": delta_rows(source, EVENTS_QUERY.format(schema=schema),
                                      {"cutoff": as_of - timedelta(days=7), "as_of": as_of}, timestamps=("ts",)),
        }
        for table, rows in rows_by_table.items():
            table_start = perf_counter()
            counts[table] = copy_rows(cursor, table, rows)
            print(f"COPY {table}: {counts[table]:,} rows in {perf_counter() - table_start:.2f}s", flush=True)
        if daily_days is None:
            try:
                with pg.transaction():
                    cursor.execute("TRUNCATE fleet.vehicle_daily")
                    counts["vehicle_daily"] = copy_rows(cursor, "vehicle_daily", daily_rows(source, schema))
            except DiskFull:
                print("Full daily history exceeded the Lakebase storage limit", flush=True)
                daily_days = FALLBACK_DAILY_DAYS
            else:
                if other_bytes + sum(table_size(cursor, table) for table in TABLES) > MAX_DATABASE_BYTES:
                    daily_days = FALLBACK_DAILY_DAYS
        daily_from = None
        if daily_days is not None:
            source.execute(f"SELECT max(local_date) FROM {schema}.vehicle_daily")
            latest_date = source.fetchone()[0]
            if latest_date is None:
                raise ValueError("No daily history to load")
            cursor.execute("TRUNCATE fleet.vehicle_daily")
            daily_from = latest_date - timedelta(days=daily_days - 1)
            counts["vehicle_daily"] = copy_rows(cursor, "vehicle_daily", daily_rows(source, schema, daily_from))
        cursor.execute("""INSERT INTO fleet.history_coverage (id, trips_from, trips_to, daily_from)
            VALUES (true, %s, %s, %s) ON CONFLICT (id) DO UPDATE SET
            trips_from = excluded.trips_from, trips_to = excluded.trips_to, daily_from = excluded.daily_from
            """, (trips_from, as_of, daily_from))
        size = other_bytes
        for table, count in counts.items():
            cursor.execute(f"ANALYZE fleet.{table}")
            actual = cursor.execute(f"SELECT count(*) FROM fleet.{table}").fetchone()[0]
            if actual != count:
                raise ValueError(f"fleet.{table}: COPY read {count} rows but counted {actual} after load")
            table_bytes = table_size(cursor, table)
            size += table_bytes
            print(f"fleet.{table} total relation size: {table_bytes:,} bytes", flush=True)
        print(f"Lakebase history coverage: trips {trips_from} to {as_of}; daily from {daily_from or 'all dates'}", flush=True)
        if size > MAX_DATABASE_BYTES:
            raise ValueError(f"Refusing to commit: projected database size {size:,} bytes exceeds {MAX_DATABASE_BYTES:,}")
    print(f"Lakebase load committed in {perf_counter() - started:.2f}s", flush=True)
    with pg.cursor() as cursor:
        print(f"pg_database_size: {database_size(cursor):,} bytes", flush=True)


def main(argv=None, spark=None):
    import psycopg
    from databricks.sdk import WorkspaceClient

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, nargs="+", required=True, help="Every backfill shard directory")
    parser.add_argument("--instance", default="fleet-lakebase")
    parser.add_argument("--host", help="Lakebase Postgres hostname (default: looked up from --instance)")
    parser.add_argument("--user", help="Lakebase database user (default: the current identity)")
    parser.add_argument("--dbname", default="databricks_postgres")
    parser.add_argument("--source-schema", required=True, help="Delta catalog.schema holding the fleet tables")
    parser.add_argument("--as-of", type=datetime.fromisoformat, required=True, help="UTC backfill end (ISO 8601)")
    parser.add_argument("--reader", help="Lakebase role (e.g. the app service principal) to grant SELECT on fleet.*")
    parser.add_argument("--daily-days", type=int, help="Load only this many local dates through the latest summary")
    parser.add_argument("--max-bytes", type=int, default=MAX_DATABASE_BYTES)
    args = parser.parse_args(argv)
    if args.as_of.utcoffset() != timedelta(0):
        parser.error("--as-of must include a UTC offset")
    if args.daily_days is not None and args.daily_days < 1:
        parser.error("--daily-days must be positive")
    globals()["MAX_DATABASE_BYTES"] = args.max_bytes

    vehicle_ids = {row["vehicle_id"] for row in parquet_rows(args.directory[0] / "vehicles.parquet")}
    workspace = WorkspaceClient()
    host = args.host or workspace.database.get_database_instance(args.instance).read_write_dns
    me = workspace.current_user.me()
    user = args.user or (me.user_name if me.user_name and "@" in me.user_name else me.application_id or me.user_name)
    token = workspace.database.generate_database_credential(
        instance_names=[args.instance], request_id=str(uuid4())).token
    if spark is None:
        from pyspark.sql import SparkSession

        spark = SparkSession.builder.getOrCreate()
    source = SparkSource(spark)
    with psycopg.connect(host=host, dbname=args.dbname, user=user, password=token,
                         sslmode="require", connect_timeout=10) as pg:
        load(pg, source, args.directory, vehicle_ids, args.source_schema, args.as_of, args.reader, args.daily_days)


if __name__ == "__main__":
    main()
