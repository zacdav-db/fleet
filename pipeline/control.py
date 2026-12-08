"""fleet_generate control steps.

  --step stop-live  remove the CURRENT pointer, cancel live simulator runs (the continuous job restarts and waits)
                    and clear that run's live checkpoint, so nothing writes while tables are rebuilt
  --step grants     USE CATALOG for the app and ingest service principals (schema-level grants are in the bundle)
  --step lakebase   load serving copies into Lakebase and grant the app's Postgres role
  --step publish    write CURRENT so the live job resumes the new snapshot
"""

import json
import shutil
from datetime import datetime, timezone

from common import bootstrap

REPO = bootstrap()

from databricks.sdk import WorkspaceClient  # noqa: E402

from common import Paths, log, parser, write_json  # noqa: E402


def stop_live(paths: Paths, args, w: WorkspaceClient) -> None:
    paths.current.unlink(missing_ok=True)
    if args.live_job_id:
        w.jobs.cancel_all_runs(job_id=int(args.live_job_id))
        log(f"cancelled active runs of live job {args.live_job_id}")
    if paths.live_dir.exists():
        shutil.rmtree(paths.live_dir)
        log(f"cleared {paths.live_dir}")


def grants(paths: Paths, args, w: WorkspaceClient) -> None:
    from pyspark.sql import SparkSession

    spark = SparkSession.builder.getOrCreate()
    for principal in filter(None, (args.app_sp, args.ingest_sp)):
        spark.sql(f"GRANT USE CATALOG ON CATALOG `{paths.catalog}` TO `{principal}`")
        log(f"USE CATALOG {paths.catalog} -> {principal}")
    # Schema-level grants are declared in the bundle (resources/fleet.yml); the bundle owns that list.


def lakebase(paths: Paths, args, w: WorkspaceClient) -> None:
    import load_lakebase

    manifest = json.loads((paths.run_dir / "manifest.json").read_text())
    argv = ["--directory", *map(str, paths.shard_dirs()), "--instance", args.instance,
            "--source-schema", f"`{paths.catalog}`.`{paths.schema}`", "--as-of", manifest["end"]]
    if args.app_sp:
        argv += ["--reader", args.app_sp]
    load_lakebase.main(argv)


def publish(paths: Paths, args, w: WorkspaceClient) -> None:
    manifest = json.loads((paths.run_dir / "manifest.json").read_text())
    if not (paths.run_dir / "snapshot.json").exists():
        raise RuntimeError("merged snapshot missing; run the merge step first")
    write_json(paths.current, {"run": paths.run, "published": datetime.now(timezone.utc).isoformat(), **manifest})
    log(f"published {paths.current}: live job will resume {paths.run}")
    if args.live_job_id:
        from databricks.sdk.service.jobs import Continuous, JobSettings, PauseStatus

        job = w.jobs.get(int(args.live_job_id))
        if job.settings.continuous and job.settings.continuous.pause_status != PauseStatus.UNPAUSED:
            w.jobs.update(int(args.live_job_id),
                          new_settings=JobSettings(continuous=Continuous(pause_status=PauseStatus.UNPAUSED)))
            log(f"unpaused live job {args.live_job_id}")


def main():
    p = parser(__doc__)
    p.add_argument("--step", choices=("stop-live", "grants", "lakebase", "publish"), required=True)
    p.add_argument("--live-job-id")
    p.add_argument("--app-sp", help="app service principal application id")
    p.add_argument("--ingest-sp", help="Zerobus ingest service principal application id")
    p.add_argument("--instance", default="fleet-lakebase")
    args = p.parse_args()
    step = {"stop-live": stop_live, "grants": grants, "lakebase": lakebase, "publish": publish}[args.step]
    step(Paths.of(args), args, WorkspaceClient())


main()
