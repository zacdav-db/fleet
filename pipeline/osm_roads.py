#!/usr/bin/env python3
"""Reduce an OSM extract to the objects OSRM's car/truck profiles use, so graph builds fit in small memory.

Keeps ways tagged highway=*, route=ferry/shuttle_train and the turn-restriction relations, plus every node and
way they reference (with all tags, so traffic signals and barriers survive). Buildings, land use and POIs,
which make up most of the file, are dropped.
"""

import argparse
import time
from pathlib import Path

import osmium

ROUTES = {"ferry", "shuttle_train"}


def wanted(obj) -> bool:
    tags = obj.tags
    if obj.is_way():
        return "highway" in tags or tags.get("route") in ROUTES
    if obj.is_relation():
        return tags.get("type") in {"restriction", "restriction:hgv"} or "restriction" in tags
    return False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pbf", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    started = time.monotonic()
    partial = args.out.with_suffix(".partial.osm.pbf")
    partial.unlink(missing_ok=True)
    kept = 0
    with osmium.BackReferenceWriter(str(partial), ref_src=str(args.pbf), overwrite=True) as writer:
        for obj in osmium.FileProcessor(str(args.pbf), osmium.osm.WAY | osmium.osm.RELATION):
            if wanted(obj):
                writer.add(obj)
                kept += 1
    partial.replace(args.out)
    print(f"Roads: kept {kept:,} ways/relations from {args.pbf.name} → {args.out} "
          f"({args.out.stat().st_size / 2**20:.0f} MiB) in {time.monotonic() - started:.0f}s")


if __name__ == "__main__":
    main()
