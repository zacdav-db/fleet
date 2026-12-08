#!/usr/bin/env python3
import argparse
from collections import defaultdict
from math import cos, radians
from pathlib import Path
import re
import struct

import numpy as np
import osmium


ROAD_CLASSES = {
    "motorway", "trunk", "primary", "secondary", "tertiary", "unclassified",
    "residential", "living_street", "service", "track", "road",
}
SETTLEMENTS = {"city": 6.0, "town": 2.0, "village": 0.8, "suburb": 1.75}
SPEED = re.compile(r"^(\d+(?:\.\d+)?)\s*(km/?h|kph|mph)?$", re.I)
EDGE = struct.Struct("<QQBBB")
DTYPE = np.dtype([("a", "<u8"), ("b", "<u8"), ("rank", "u1"), ("forward", "u1"), ("backward", "u1")])
MAGIC = b"AUSPD002"


def numeric_limit(text):
    if not text:
        return None
    match = SPEED.fullmatch(text.strip())
    if not match:
        return None
    number = float(match[1]) * (1.609344 if (match[2] or "").lower() == "mph" else 1)
    return round(number) if 5 <= number <= 150 else None


def settlement_index(pbf):
    places = defaultdict(list)
    proc = osmium.FileProcessor(pbf, osmium.osm.NODE).with_filter(
        osmium.filter.TagFilter(*(("place", place) for place in SETTLEMENTS))
    )
    named = 0
    for node in proc:
        lon, lat = node.location.lon, node.location.lat
        # Smaller town nodes often represent small communities while cities also
        # have separately tagged suburbs across the built-up footprint.
        radius = SETTLEMENTS[node.tags["place"]]
        x, y = int(lon * 10), int(abs(lat) * 10)
        for dx in (-1, 0, 1):
            for dy in (-1, 0, 1):
                places[(x + dx, y + dy)].append((lon, lat, radius * radius))
        named += 1
    return places, named


def inferred_limit(tags, road, lon, lat, places):
    state = tags.get("addr:state", "").strip().upper()
    nt = state == "NT" or (not state and 129 <= lon < 138 and lat >= -26)
    wa = state == "WA" or (not state and lon < 129)
    tas = state == "TAS" or (not state and lat < -39.4 and 143 <= lon <= 149)
    rural = 110 if nt or wa else 100
    if tas and tags.get("surface") in {"unpaved", "gravel", "dirt", "ground", "sand", "compacted"}:
        rural = 80
    urban = 60 if nt else 50
    tags_hint = " ".join((tags.get("maxspeed:type", ""), tags.get("zone:traffic", ""),
                          tags.get("source:maxspeed", ""), tags.get("maxspeed", ""))).lower()
    if "rural" in tags_hint:
        return rural
    if "urban" in tags_hint:
        return urban
    if road == "living_street" or "shared" in tags_hint:
        return 10
    if road == "residential":
        return urban
    if road == "service":
        return 30
    if road.endswith("_link"):
        return min(rural, 60)
    if road == "motorway":
        return rural
    scale = 111.195 * cos(radians(lat))
    for x, y, radius2 in places.get((int(lon * 10), int(abs(lat) * 10)), ()):
        if ((x - lon) * scale) ** 2 + ((y - lat) * 111.195) ** 2 <= radius2:
            return urban
    return rural


def export_limits(pbf, out):
    places, named = settlement_index(pbf)
    print(f"Indexed {named:,} OSM city/town/village/suburb points", flush=True)
    raw = out.with_suffix(".unsorted")
    partial = out.with_suffix(".partial")
    ways = edges = tagged = 0
    processor = osmium.FileProcessor(pbf).with_locations("flex_mem").with_filter(
        osmium.filter.EntityFilter(osmium.osm.WAY)
    ).with_filter(osmium.filter.KeyFilter("highway"))
    try:
        with raw.open("wb") as stream:
            buffer = bytearray()
            for way in processor:
                tags = way.tags
                road = tags["highway"]
                if (road not in ROAD_CLASSES and not road.endswith("_link")) or len(way.nodes) < 2:
                    continue
                common = numeric_limit(tags.get("maxspeed"))
                forward = numeric_limit(tags.get("maxspeed:forward")) or common
                backward = numeric_limit(tags.get("maxspeed:backward")) or common
                flags = (int(forward is not None) << 1) | int(backward is not None)
                if not forward or not backward:
                    center = way.nodes[len(way.nodes) // 2].location
                    if not center.valid():
                        continue
                    default = inferred_limit(tags, road, center.lon, center.lat, places)
                    forward = forward or default
                    backward = backward or default
                nodes = iter(way.nodes)
                a = next(nodes).ref
                for node in nodes:
                    b = node.ref
                    if a < b:
                        buffer.extend(EDGE.pack(a, b, flags ^ 3, forward, backward))
                    elif b < a:
                        rev = ((flags & 1) << 1) | ((flags & 2) >> 1)
                        buffer.extend(EDGE.pack(b, a, rev ^ 3, backward, forward))
                    a = b
                if len(buffer) >= 2**20:
                    stream.write(buffer)
                    edges += len(buffer) // EDGE.size
                    buffer.clear()
                ways += 1
                tagged += bool(flags)
            stream.write(buffer)
            edges += len(buffer) // EDGE.size
        records = np.fromfile(raw, dtype=DTYPE)
        records.sort(order=("a", "b", "rank"))
        with partial.open("wb") as stream:
            stream.write(MAGIC)
            records.tofile(stream)
        partial.replace(out)
    finally:
        raw.unlink(missing_ok=True)
        partial.unlink(missing_ok=True)
    print(f"Limits: {edges:,} edges from {ways:,} highway ways; {tagged:,} ways with numeric speed tags → {out}")


def main():
    parser = argparse.ArgumentParser(description="Extract road metadata from the Australian Geofabrik PBF")
    parser.add_argument("kind", choices=["speed-limits"])
    parser.add_argument("--pbf", type=Path, default=Path("data/osm/australia-latest.osm.pbf"))
    parser.add_argument("--out", type=Path, default=Path("data/osm/speed-limits.bin"))
    args = parser.parse_args()
    args.out.parent.mkdir(parents=True, exist_ok=True)
    export_limits(args.pbf, args.out)


if __name__ == "__main__":
    main()
