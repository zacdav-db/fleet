"""fleet_generate: download the Australia extract and derive the inputs the simulator needs.

Steps (each a separate serverless task so they run in parallel and fit 2 cores / 8 GB):
  download      Geofabrik australia-latest.osm.pbf -> assets/osm/ (kept unless --refresh)
  roads         routing-only extract for OSRM     -> assets/osm/roads.osm.pbf
  speed-limits  OSM/inferred limits per node pair -> assets/osm/speed-limits.bin
  fuel          public fuel stations              -> assets/osm/fuel-stations.json
  depots        real depot sites + yard slots     -> assets/osm/depot-sites.json

Derived outputs record the source extract's MD5 in ``<output>.source`` and are rebuilt only when it changes.
"""

import hashlib
import subprocess
import sys
import urllib.request

from common import bootstrap

REPO = bootstrap()

from common import Paths, fetch, local_dir, log, parser, save, run  # noqa: E402

OUTPUTS = {
    "roads": "roads.osm.pbf",
    "speed-limits": "speed-limits.bin",
    "fuel": "fuel-stations.json",
    "depots": "depot-sites.json",
}


def md5(path) -> str:
    digest = hashlib.md5()
    with open(path, "rb") as f:
        while chunk := f.read(16 * 2**20):
            digest.update(chunk)
    return digest.hexdigest()


def download(paths: Paths, url: str, refresh: bool) -> None:
    target = paths.osm / "australia-latest.osm.pbf"
    if target.exists() and (paths.osm / "australia-latest.osm.pbf.md5").exists() and not refresh:
        log(f"keeping {target} ({target.stat().st_size / 2**20:,.0f} MiB); pass --refresh to update")
        return
    local = local_dir("osm") / "australia-latest.osm.pbf"
    expected = urllib.request.urlopen(url + ".md5", timeout=60).read().decode().split()[0]
    run(["curl", "-sSfL", "--retry", "5", "--retry-delay", "10", "-o", local, url])
    actual = md5(local)
    if actual != expected:
        raise RuntimeError(f"MD5 mismatch for {url}: {actual} != {expected}")
    save(local, target)
    (paths.osm / "australia-latest.osm.pbf.md5").write_text(actual)


def derive(paths: Paths, step: str, force: bool) -> None:
    source_md5 = (paths.osm / "australia-latest.osm.pbf.md5").read_text().strip()
    target = paths.osm / OUTPUTS[step]
    marker = target.with_name(target.name + ".source")
    if target.exists() and marker.exists() and marker.read_text().strip() == source_md5 and not force:
        log(f"{target} is current for extract {source_md5}")
        return
    pbf = fetch(paths.osm / "australia-latest.osm.pbf")
    out = local_dir("osm") / OUTPUTS[step]
    scripts = REPO / "pipeline"
    py = sys.executable
    if step == "roads":
        run([py, scripts / "osm_roads.py", "--pbf", pbf, "--out", out])
    elif step == "speed-limits":
        run([py, scripts / "osm_metadata.py", "speed-limits", "--pbf", pbf, "--out", out])
    elif step == "fuel":
        run([py, scripts / "osm_fuel.py", "--pbf", pbf, "--out", out])
    elif step == "depots":
        run([py, scripts / "osm_depots.py", "--pbf", pbf, "--hubs", REPO / "sim" / "data" / "hubs.json", "--out", out])
    save(out, target)
    marker.write_text(source_md5)


def main():
    p = parser(__doc__)
    p.add_argument("--step", required=True, choices=["download", *OUTPUTS])
    p.add_argument("--osm-url", required=True)
    p.add_argument("--refresh", action="store_true", help="re-download the extract")
    p.add_argument("--force", action="store_true", help="rebuild derived outputs")
    args = p.parse_args()
    paths = Paths.of(args)
    if args.step == "download":
        download(paths, args.osm_url, args.refresh)
    else:
        derive(paths, args.step, args.force)


main()
