"""fleet_generate: load every backfill shard into Delta tables in <catalog>.<schema>, then build serving tables.

Runs the repo's sql/load.sql, sql/serving.sql and sql/trip_paths.sql on serverless Spark. ``workspace.fleet``
in those scripts is replaced by the target schema, and ``parquet.`__RAW_RUN__/<table>``` by temporary views
that union all shard directories. Existing fleet tables are replaced, so the job can be rerun end to end
(fleet_generate stops the live writer before this step).
"""

import json
import re

from common import bootstrap

REPO = bootstrap()

from pyspark.sql import SparkSession  # noqa: E402

from common import Paths, log, parser  # noqa: E402

UNION_TABLES = ("telemetry", "trips", "events", "maintenance", "trip_paths")
REFERENCE_TABLES = ("vehicles", "drivers", "depots", "stops")
BASE_TABLES = ("telemetry", "vehicles", "drivers", "depots", "stops", "trips", "events", "maintenance",
               "fuel_stations", "trip_paths", "vehicle_daily")
RAW = re.compile(r"parquet\.`__RAW_RUN__/([a-z_]+?)(?:\.parquet)?`")


def statements(script: str):
    for statement in re.split(r";\s*\n(?=\n|\Z)", script):
        if statement.strip():
            yield statement.strip().removesuffix(";")


def fuel_rows(catalog_json: dict):
    catalog = catalog_json["catalog"]
    fuel = catalog["fuel"]
    for stop_id, station in enumerate(fuel["stations"], fuel["first_stop"]):
        truck = catalog["stops"][stop_id].get("truck")
        yield (station["id"], stop_id, station.get("name"), station.get("brand"),
               station["position"]["lat"], station["position"]["lon"],
               truck["point"]["lat"] if truck else None, truck["point"]["lon"] if truck else None,
               bool(station["diesel"]), bool(station["truck_access"]), bool(station["truck_facilities"]))


def register_raw(spark, paths: Paths) -> None:
    shards = paths.shard_dirs()
    if not shards:
        raise RuntimeError(f"no completed shards under {paths.raw}")
    log(f"loading {len(shards)} shards from {paths.raw}")
    for table in UNION_TABLES:
        sources = [str(s / table) if table == "telemetry" else str(s / f"{table}.parquet") for s in shards]
        # Each shard's telemetry/date=… tree is its own partition root; the SQL doesn't need the date column,
        # so read the files directly instead of inferring partitions across conflicting roots.
        reader = spark.read.option("recursiveFileLookup", "true") if table == "telemetry" else spark.read
        reader.parquet(*sources).createOrReplaceTempView(f"raw_{table}")
    for table in REFERENCE_TABLES:
        spark.read.parquet(str(shards[0] / f"{table}.parquet")).createOrReplaceTempView(f"raw_{table}")
    snapshot = json.loads((paths.run_dir / "catalog.json").read_text())
    schema = ("fuel_station_id string, stop_id int, name string, brand string, lat double, lon double, "
              "truck_lat double, truck_lon double, diesel boolean, truck_access boolean, truck_facilities boolean")
    spark.createDataFrame(list(fuel_rows(snapshot)), schema).createOrReplaceTempView("raw_fuel_stations")


def run_script(spark, name: str, target: str) -> None:
    script = (REPO / "sql" / name).read_text().replace("workspace.fleet", target)
    script = RAW.sub(lambda m: f"raw_{m.group(1)}", script)
    for statement in statements(script):
        first = statement.splitlines()[0][:110]
        log(f"{name}: {first}")
        spark.sql(statement)


def main():
    p = parser(__doc__)
    args = p.parse_args()
    paths = Paths.of(args)
    target = f"`{paths.catalog}`.`{paths.schema}`"
    spark = SparkSession.builder.getOrCreate()
    spark.conf.set("spark.sql.session.timeZone", "UTC")
    register_raw(spark, paths)
    for table in BASE_TABLES:
        spark.sql(f"DROP TABLE IF EXISTS {target}.`{table}`")
    run_script(spark, "load.sql", target)
    run_script(spark, "serving.sql", target)
    run_script(spark, "trip_paths.sql", target)
    for table in ("telemetry", "trips", "events", "trip_paths", "vehicle_daily"):
        n = spark.sql(f"SELECT count(*) AS n FROM {target}.`{table}`").first()["n"]
        log(f"{target}.{table}: {n:,} rows")


main()
