"""fleet_generate: build an OSRM MLD graph (car or truck profile) from the routing extract.

The graph lands in assets/osrm/<profile>/ with ``.complete`` recording the extract MD5 and profile hash,
so reruns skip the build unless the map or profile changed.
"""

import hashlib

from common import bootstrap

REPO = bootstrap()

import osrm_local  # noqa: E402
from common import Paths, fetch, local_dir, log, parser, save  # noqa: E402


def main():
    p = parser(__doc__)
    p.add_argument("--profile", choices=("car", "truck"), required=True)
    p.add_argument("--force", action="store_true")
    args = p.parse_args()
    paths = Paths.of(args)
    source_md5 = (paths.osm / "roads.osm.pbf.source").read_text().strip()
    profile_hash = hashlib.sha256((REPO / "pipeline" / "truck.lua").read_bytes()).hexdigest()[:12] \
        if args.profile == "truck" else "builtin"
    key = f"{args.profile}:{osrm_local.TAG}:{source_md5}:{profile_hash}"
    target = paths.osrm / args.profile
    if (target / ".complete").exists() and (target / ".complete").read_text() == key and not args.force:
        log(f"{target} is current ({key})")
        return
    runtime = osrm_local.Runtime.ensure(local_dir("osrm-runtime"), paths.osrm)
    pbf = fetch(paths.osm / "roads.osm.pbf")
    out = local_dir("graph") / args.profile
    osrm_local.build_graph(runtime, pbf, args.profile, out, threads=2)
    (out / ".complete").write_text(key)
    save(out, target)


main()
