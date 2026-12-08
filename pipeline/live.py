"""fleet_live: continuous job entry point for the real-time fleet clock.

Waits until fleet_generate has published a dataset (assets/CURRENT.json), then runs pipeline/run_live.py with
local OSRM servers, writing positions/events to Lakebase and telemetry/events to Delta via Zerobus. On any
failure the process exits non-zero and the continuous job restarts it from the last checkpoint.
"""

import json
import time

from common import bootstrap

REPO = bootstrap()

from common import Paths, log, parser  # noqa: E402

WAIT_LOG_S = 600


def wait_for_dataset(paths: Paths, max_wait_s: int) -> dict:
    """Block until fleet_generate has published a dataset; returns CURRENT.json (its ``run`` names the dataset)."""
    started = time.monotonic()
    last_log = None
    while True:
        if paths.current.exists():
            current = json.loads(paths.current.read_text())
            if (paths.assets / "runs" / current["run"] / "snapshot.json").exists():
                return current
        if last_log is None or time.monotonic() - last_log >= WAIT_LOG_S:
            log(f"waiting for fleet_generate to publish {paths.current}")
            last_log = time.monotonic()
        if time.monotonic() - started > max_wait_s:
            raise SystemExit(f"no published dataset after {max_wait_s}s")
        time.sleep(30)


def main():
    p = parser(__doc__, run=False)
    p.add_argument("--zerobus-endpoint", required=True)
    p.add_argument("--secret-scope", required=True)
    p.add_argument("--instance", required=True)
    p.add_argument("--workers", default="2")
    p.add_argument("--max-wait", type=int, default=23 * 3600)
    args = p.parse_args()
    current = wait_for_dataset(Paths.of(args), args.max_wait)
    paths = Paths(args.catalog, args.schema, current["run"])  # follow whichever dataset was published last
    log(f"resuming published run {paths.run} ({current.get('vehicles')} vehicles, ended {current.get('end')})")
    paths.live_dir.mkdir(parents=True, exist_ok=True)
    import run_live

    argv = [
        "--snapshot", str(paths.run_dir / "snapshot.json"),
        "--checkpoint", str(paths.live_dir / "checkpoint.json"),
        "--binary-cache-dir", str(paths.bin), "--source-dir", str(REPO / "sim"),
        "--car-graph", str(paths.osrm / "car"), "--truck-graph", str(paths.osrm / "truck"),
        "--speed-limits", str(paths.osm / "speed-limits.bin"), "--osrm-runtime-cache", str(paths.osrm),
        "--workers", args.workers, "--table-prefix", paths.fq, "--zerobus-endpoint", args.zerobus_endpoint,
        "--job-secret-scope", args.secret_scope, "--allow-missing-zerobus", "--instance", args.instance,
        "--report-interval", "300", "--metrics-file", str(paths.live_dir / "metrics.txt"),
    ]
    log("starting run_live " + " ".join(argv))
    run_live.main(argv)


main()
