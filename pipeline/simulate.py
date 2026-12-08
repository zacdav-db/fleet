"""fleet_generate: build the fleet catalog, run one backfill shard, or merge shard snapshots.

  --step catalog   snap depots/customers/fuel with local OSRM, write assets/runs/<run>/catalog.json and the
                   shard list (task value ``shards``) for the for-each backfill
  --step backfill  simulate one shard (one depot's vehicles) for the whole window, save
                   raw/<run>/shard-NN/ (Parquet) and assets/runs/<run>/shards/snapshot-NN.json
  --step merge     merge every shard's actors into assets/runs/<run>/snapshot.json for the live clock
"""

import json
import shutil
import time
from datetime import datetime, timedelta, timezone

from common import bootstrap

REPO = bootstrap()

from common import (  # noqa: E402
    Paths, fetch, fleetsim, local_dir, log, osrm_servers, parser, save, run, task_value, write_json,
)


def osm_inputs(paths: Paths) -> dict:
    return {
        "--speed-limits": fetch(paths.osm / "speed-limits.bin"),
        "--fuel-stations": fetch(paths.osm / "fuel-stations.json"),
        "--depot-sites": fetch(paths.osm / "depot-sites.json"),
    }


def catalog(paths: Paths, args) -> None:
    binary = fleetsim(paths, REPO)
    end = datetime.now(timezone.utc).replace(minute=0, second=0, microsecond=0)
    start = end - timedelta(days=args.days)
    out = local_dir("run") / "catalog.json"
    out.unlink(missing_ok=True)
    inputs = osm_inputs(paths)
    with osrm_servers(paths) as (car, truck):
        cmd = [binary, "catalog", "--out", out, "--vehicles", args.vehicles, "--seed", args.seed,
               "--start", start.date().isoformat(), "--start-hour", start.hour,
               "--osrm-url", car, "--truck-osrm-url", truck, "--workers", 2]
        for flag, value in inputs.items():
            cmd += [flag, value]
        run(cmd)
    depots = len(json.loads(out.read_text())["catalog"]["depots"])
    shards = args.shards or depots
    save(out, paths.run_dir / "catalog.json")
    write_json(paths.run_dir / "manifest.json", {
        "run": paths.run, "vehicles": args.vehicles, "days": args.days, "seed": args.seed,
        "start": start.isoformat(), "end": end.isoformat(), "shards": shards, "depots": depots,
        "created": datetime.now(timezone.utc).isoformat(),
    })
    # A new catalog invalidates any shards from an earlier generation of this run.
    for stale in (paths.raw, paths.run_dir / "shards"):
        if stale.exists():
            shutil.rmtree(stale)
    task_value("shards", list(range(shards)))
    log(f"catalog: {args.vehicles} vehicles, {depots} depots, {shards} shards, {start} -> {end}")


def backfill(paths: Paths, args) -> None:
    manifest = json.loads((paths.run_dir / "manifest.json").read_text())
    shard, shards = args.shard, manifest["shards"]
    binary = fleetsim(paths, REPO)
    snapshot = fetch(paths.run_dir / "catalog.json")
    out = local_dir("out") / f"shard-{shard:02d}"
    if out.exists():
        shutil.rmtree(out)
    inputs = osm_inputs(paths)
    started = time.monotonic()
    with osrm_servers(paths) as (car, truck):
        cmd = [binary, "backfill", "--catalog", snapshot, "--shard", shard, "--shards", shards,
               "--days", manifest["days"], "--out", out, "--osrm-url", car, "--truck-osrm-url", truck,
               "--workers", 2, "--speed-limits", inputs["--speed-limits"]]
        run(cmd)
    log(f"shard {shard}/{shards} simulated in {time.monotonic() - started:.0f}s")
    snap = out / "snapshot.json"
    save(snap, paths.run_dir / "shards" / f"snapshot-{shard:02d}.json")
    snap.unlink()
    (out / "_SUCCESS").write_text(datetime.now(timezone.utc).isoformat())
    save(out, paths.shard_dir(shard))


def merge(paths: Paths, args) -> None:
    manifest = json.loads((paths.run_dir / "manifest.json").read_text())
    shards = manifest["shards"]
    binary = fleetsim(paths, REPO)
    parts = [fetch(paths.run_dir / "shards" / f"snapshot-{i:02d}.json") for i in range(shards)]
    missing = [i for i in range(shards) if not (paths.shard_dir(i) / "_SUCCESS").exists()]
    if missing:
        raise RuntimeError(f"backfill shards missing output: {missing}")
    out = local_dir("run") / "snapshot.json"
    run([binary, "merge-snapshots", "--shards", shards, "--out", out, *parts])
    save(out, paths.run_dir / "snapshot.json")


def main():
    p = parser(__doc__)
    p.add_argument("--step", choices=("catalog", "backfill", "merge"), required=True)
    p.add_argument("--vehicles", type=int, default=3000)
    p.add_argument("--days", type=int, default=365)
    p.add_argument("--seed", type=int, default=42)
    p.add_argument("--shards", type=int, default=0, help="0 = one shard per depot")
    p.add_argument("--shard", type=int)
    args = p.parse_args()
    paths = Paths.of(args)
    {"catalog": catalog, "backfill": backfill, "merge": merge}[args.step](paths, args)


main()
