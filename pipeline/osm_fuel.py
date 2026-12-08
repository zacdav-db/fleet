#!/usr/bin/env python3
import argparse
import json
from pathlib import Path

import osmium


def center(entity):
    if isinstance(entity, osmium.osm.Node):
        return entity.location.lon, entity.location.lat
    points = [(node.lon, node.lat) for node in entity.nodes if node.location.valid()]
    if not points:
        return None
    if len(points) > 2 and points[0] == points[-1]:
        x0, y0 = points[0]
        area = sx = sy = 0.0
        for (x, y), (u, v) in zip(points, points[1:]):
            x, y, u, v = x - x0, y - y0, u - x0, v - y0
            cross = x * v - u * y
            area += cross
            sx += (x + u) * cross
            sy += (y + v) * cross
        if area:
            return x0 + sx / (3 * area), y0 + sy / (3 * area)
        points.pop()
    return tuple(sum(axis) / len(points) for axis in zip(*points))


def export(pbf, out):
    proc = osmium.FileProcessor(pbf).with_locations("flex_mem").with_filter(
        osmium.filter.EntityFilter(osmium.osm.NODE | osmium.osm.WAY)
    ).with_filter(osmium.filter.TagFilter(("amenity", "fuel")))
    stations = []
    for entity in proc:
        point = center(entity)
        if point is None or entity.tags.get("access") in {"private", "no"}:
            continue
        tags = entity.tags
        lon, lat = point
        stations.append({
            "id": f"{entity.type_str()}{entity.id}",
            "position": {"lon": lon, "lat": lat},
            "name": tags.get("name"),
            "brand": tags.get("brand"),
            "diesel": tags.get("fuel:diesel") != "no",
            "truck_access": tags.get("hgv") != "no",
            "truck_facilities": tags.get("hgv") in {"yes", "designated"} or
                tags.get("fuel:adblue") == "yes" or tags.get("fuel:truck_diesel") == "yes",
        })
    partial = out.with_suffix(".partial")
    partial.write_text(json.dumps(stations, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    partial.replace(out)
    print(f"Fuel: {len(stations):,} public OSM station nodes/ways → {out}")


def main():
    parser = argparse.ArgumentParser(description="Extract OSM fuel stations")
    parser.add_argument("--pbf", type=Path, default=Path("data/osm/australia-latest.osm.pbf"))
    parser.add_argument("--out", type=Path, default=Path("data/osm/fuel-stations.json"))
    args = parser.parse_args()
    args.out.parent.mkdir(parents=True, exist_ok=True)
    export(args.pbf, args.out)


if __name__ == "__main__":
    main()
