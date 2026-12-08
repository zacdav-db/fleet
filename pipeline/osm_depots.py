#!/usr/bin/env python3
"""Choose a real OpenStreetMap depot site, road entrance and yard parking slots for every fleet hub.

For each hub in sim/data/hubs.json this picks a warehouse/industrial building near the hub coordinate
(preferably inside landuse=industrial), the closest point on a *local* road next to it (the simulator
snaps that point with OSRM, so depots no longer sit on arterial centrelines), and a list of parking
slots on open ground around the building, laid out in tidy rows and ordered nearest-to-entrance first.

Output (``--out``) is a JSON list sorted by hub id:

    [{"hub_id": 0, "hub": "Sydney", "osm_id": "w123", "name": null,
      "site": {"lon": .., "lat": ..}, "entrance": {"lon": .., "lat": ..},
      "yard": [{"lon": .., "lat": .., "heading": deg}, ...]}]

``heading`` is the parked vehicle's nose direction in degrees clockwise from north: rows run along the
building's long axis and vehicles park side by side, nose towards the building.

Requires osmium (pyosmium 4.x), shapely>=2 and numpy; matplotlib only for ``--plots``.
"""

import argparse
import json
import math
import sys
from collections import defaultdict
from pathlib import Path

import numpy as np
import osmium
import shapely
from shapely import affinity
from shapely.geometry import LineString, MultiPolygon, Polygon
from shapely.ops import nearest_points, unary_union

EARTH = 111_195.0  # metres per degree of latitude, as in sim/src/model.rs
CELL = 0.05  # degrees; coarse grid used to find which hub(s) an OSM object is near

PREFERRED = {"warehouse", "industrial", "logistics", "depot", "transportation", "manufacture"}
FALLBACK = {"commercial", "retail", "yes", "shed", "storage", "service"}
LOCAL_ROADS = {"service", "residential", "unclassified", "tertiary", "living_street", "road"}
MAJOR_WIDTH = {"motorway": 14.0, "trunk": 14.0, "primary": 11.0, "secondary": 9.0,
               "motorway_link": 8.0, "trunk_link": 8.0, "primary_link": 8.0, "secondary_link": 8.0}
NON_ROADS = {"footway", "path", "cycleway", "steps", "pedestrian", "bridleway", "proposed",
             "construction", "platform", "corridor", "elevator", "via_ferrata", "raceway", "bus_stop"}

SLOT_ACROSS = 4.5  # metres between neighbouring vehicles in a row
SLOT_ALONG = 10.0  # metres between rows (vehicle length plus aisle)
FOOTPRINT = (2.4, 6.0)  # width, length of the clear rectangle each slot needs
ROAD_CLEARANCE = 6.0
BUFFERS = (220.0,)  # how far from the building slots may go
MAX_ENTRANCE_M = 300.0
CANDIDATES = 40
RELAXED_RADIUS = 1.6  # radius multiplier for the fallback pass


class Projection:
    """Equirectangular projection around a hub, in metres."""

    def __init__(self, lon, lat):
        self.lon0, self.lat0 = lon, lat
        self.kx = EARTH * math.cos(math.radians(lat))

    def xy(self, coords):
        return [((lon - self.lon0) * self.kx, (lat - self.lat0) * EARTH) for lon, lat in coords]

    def lonlat(self, x, y):
        return self.lon0 + x / self.kx, self.lat0 + y / EARTH


def hub_cells(hubs, margin_m):
    """Map coarse grid cells to the hubs whose (radius + margin) box overlaps them."""
    cells = defaultdict(list)
    boxes = {}
    for hub in hubs:
        dlat = margin_m / EARTH
        dlon = margin_m / (EARTH * math.cos(math.radians(hub["lat"])))
        box = (hub["lon"] - dlon, hub["lat"] - dlat, hub["lon"] + dlon, hub["lat"] + dlat)
        boxes[hub["id"]] = box
        for cx in range(math.floor(box[0] / CELL), math.floor(box[2] / CELL) + 1):
            for cy in range(math.floor(box[1] / CELL), math.floor(box[3] / CELL) + 1):
                cells[(cx, cy)].append(hub["id"])
    return cells, boxes


def bbox_hubs(minx, miny, maxx, maxy, cells, boxes):
    """Hub ids whose box intersects a lon/lat bounding box."""
    found = set()
    if (maxx - minx) / CELL * (maxy - miny) / CELL > 400:
        candidates = boxes.keys()
    else:
        candidates = set()
        for cx in range(math.floor(minx / CELL), math.floor(maxx / CELL) + 1):
            for cy in range(math.floor(miny / CELL), math.floor(maxy / CELL) + 1):
                candidates.update(cells.get((cx, cy), ()))
    for hub_id in candidates:
        bx = boxes[hub_id]
        if minx <= bx[2] and maxx >= bx[0] and miny <= bx[3] and maxy >= bx[1]:
            found.add(hub_id)
    return found


def ring(nodes):
    coords = [(n.lon, n.lat) for n in nodes]
    return coords if len(coords) >= 4 else None


def collect(pbf, hubs, margin_m, locations="flex_mem"):
    """Stream the PBF once and keep buildings, landuse, roads, rail and water near each hub."""
    cells, boxes = hub_cells(hubs, margin_m)
    data = {hub["id"]: {"buildings": [], "industrial": [], "roads": [], "rail": [], "water": []} for hub in hubs}
    proc = (osmium.FileProcessor(str(pbf))
            .with_locations(locations)
            .with_areas(osmium.filter.KeyFilter("building", "landuse", "natural"))
            .with_filter(osmium.filter.EntityFilter(osmium.osm.WAY | osmium.osm.AREA))
            .with_filter(osmium.filter.KeyFilter("building", "landuse", "highway", "railway", "natural")))
    seen = 0
    for obj in proc:
        seen += 1
        tags = obj.tags
        try:
            if isinstance(obj, osmium.osm.Area):
                building = tags.get("building")
                landuse = tags.get("landuse")
                water = tags.get("natural") == "water"
                if not (building or landuse == "industrial" or water) or building in {"no", "roof"}:
                    continue
                if tags.get("highway"):
                    continue
                if building:
                    # Buildings are small: test one node before converting the whole footprint.
                    first = next(iter(next(iter(obj.outer_rings()), ())), None)
                    if first is None or not bbox_hubs(first.lon, first.lat, first.lon, first.lat, cells, boxes):
                        continue
                polys = []
                for outer in obj.outer_rings():
                    shell = ring(outer)
                    if shell is None:
                        continue
                    holes = [h for h in (ring(inner) for inner in obj.inner_rings(outer)) if h]
                    polys.append((shell, holes))
                if not polys:
                    continue
                if building:
                    lon, lat = polys[0][0][0]
                    targets = bbox_hubs(lon, lat, lon, lat, cells, boxes)
                else:
                    lons = [c[0] for shell, _ in polys for c in shell]
                    lats = [c[1] for shell, _ in polys for c in shell]
                    targets = bbox_hubs(min(lons), min(lats), max(lons), max(lats), cells, boxes)
                if not targets:
                    continue
                osm_id = ("w" if obj.from_way() else "r") + str(obj.orig_id())
                if building:
                    record = ("buildings", (osm_id, building, tags.get("name"), polys))
                elif landuse == "industrial":
                    record = ("industrial", (osm_id, polys))
                else:
                    record = ("water", (osm_id, polys))
                for hub_id in targets:
                    data[hub_id][record[0]].append(record[1])
            elif isinstance(obj, osmium.osm.Way):
                highway = tags.get("highway")
                railway = tags.get("railway")
                if highway in NON_ROADS or tags.get("area") == "yes":
                    highway = None
                if railway not in {"rail", "light_rail", "tram", "subway", "narrow_gauge"} or tags.get("tunnel"):
                    railway = None
                if not (highway or railway):
                    continue
                coords = [(n.lon, n.lat) for n in obj.nodes]
                if len(coords) < 2:
                    continue
                lons = [c[0] for c in coords]
                lats = [c[1] for c in coords]
                targets = bbox_hubs(min(lons), min(lats), max(lons), max(lats), cells, boxes)
                if not targets:
                    continue
                if highway:
                    access = tags.get("motor_vehicle") or tags.get("vehicle") or tags.get("access")
                    record = ("roads", (f"w{obj.id}", highway, tags.get("name") or tags.get("ref"),
                                        access, tags.get("service"), coords))
                else:
                    record = ("rail", (f"w{obj.id}", coords))
                for hub_id in targets:
                    data[hub_id][record[0]].append(record[1])
        except osmium.InvalidLocationError:
            continue  # objects clipped by a regional extract
    return data, seen


def polygon(proj, polys):
    parts = []
    for shell, holes in polys:
        poly = Polygon(proj.xy(shell), [proj.xy(h) for h in holes])
        if not poly.is_valid:
            poly = shapely.make_valid(poly)
        parts.extend(g for g in getattr(poly, "geoms", [poly]) if isinstance(g, Polygon) and g.area > 0)
    if not parts:
        return None
    return parts[0] if len(parts) == 1 else MultiPolygon(parts)


class HubGeometry:
    def __init__(self, hub, raw):
        self.hub = hub
        self.proj = Projection(hub["lon"], hub["lat"])
        self.buildings = []
        for osm_id, kind, name, polys in raw["buildings"]:
            geom = polygon(self.proj, polys)
            if geom is not None:
                self.buildings.append({"osm_id": osm_id, "kind": kind, "name": name, "geom": geom})
        self.industrial = [g for g in (polygon(self.proj, p) for _, p in raw["industrial"]) if g is not None]
        self.water = [g for g in (polygon(self.proj, p) for _, p in raw["water"]) if g is not None]
        self.roads = []
        for osm_id, kind, name, access, service, coords in raw["roads"]:
            line = LineString(self.proj.xy(coords))
            if line.length > 0:
                self.roads.append({"osm_id": osm_id, "kind": kind, "name": name, "access": access,
                                   "service": service, "geom": line})
        self.rail = [LineString(self.proj.xy(c)) for _, c in raw["rail"]]
        self.building_tree = shapely.STRtree([b["geom"] for b in self.buildings]) if self.buildings else None
        self.industrial_tree = shapely.STRtree(self.industrial) if self.industrial else None
        self.road_tree = shapely.STRtree([r["geom"] for r in self.roads]) if self.roads else None
        self.rail_tree = shapely.STRtree(self.rail) if self.rail else None
        self.water_tree = shapely.STRtree(self.water) if self.water else None

    def near(self, tree, items, geom, distance):
        if tree is None:
            return []
        return [items[i] for i in tree.query(geom, predicate="dwithin", distance=distance)]

    def industrial_for(self, geom):
        return self.near(self.industrial_tree, self.industrial, geom, 1.0)

    def candidates(self, radius, relaxed=False):
        """Candidate depot buildings ranked by score (metres from the hub plus penalties).

        The relaxed pass, used only when the strict one finds nothing (small regional towns), widens the
        radius and accepts smaller sheds and generic buildings outside mapped industrial land.
        """
        out = []
        min_area, max_area = (600, 200_000) if relaxed else (1_500, 150_000)
        for b in self.buildings:
            kind = b["kind"]
            if kind not in PREFERRED and kind not in FALLBACK:
                continue
            area = b["geom"].area
            if not min_area <= area <= max_area:
                continue
            centroid = b["geom"].centroid
            distance = math.hypot(centroid.x, centroid.y)
            if distance > radius * (RELAXED_RADIUS if relaxed else 1.0):
                continue
            in_industrial = bool(self.industrial_for(b["geom"]))
            if kind in FALLBACK and not in_industrial and not (relaxed and kind != "yes"):
                continue
            penalty = 0.0 if in_industrial else 3_000.0
            penalty += 0.0 if kind in PREFERRED else 1_500.0
            if area < 5_000:
                penalty += 900.0 * math.log(5_000 / area)
            elif area > 40_000:
                penalty += 900.0 * math.log(area / 40_000)
            out.append((distance + penalty, distance, in_industrial, b))
        out.sort(key=lambda c: c[0])
        return out

    def barriers(self, geom, distance):
        """Lines that split land into blocks: public non-service roads and railways."""
        lines = [r["geom"] for r in self.near(self.road_tree, self.roads, geom, distance)
                 if r["kind"] not in {"service", "track"}]
        return lines + self.near(self.rail_tree, self.rail, geom, distance)

    def entrance(self, geom):
        """Closest public local road whose straight connector to the site crosses no rail, major road or water."""
        hard = [r for r in self.near(self.road_tree, self.roads, geom, MAX_ENTRANCE_M + 50)
                if r["kind"] in MAJOR_WIDTH]
        rails = self.near(self.rail_tree, self.rail, geom, MAX_ENTRANCE_M + 50)
        water = self.near(self.water_tree, self.water, geom, MAX_ENTRANCE_M + 50)
        best = None
        for road in self.near(self.road_tree, self.roads, geom, MAX_ENTRANCE_M):
            kind = road["kind"]
            if road["access"] in {"private", "no", "destination_only"} or road["service"] == "emergency_access":
                continue
            if kind in LOCAL_ROADS:
                rank = 0.0
            elif kind == "secondary":
                rank = 1_000.0  # last resort
            else:
                continue
            if road["service"] in {"parking_aisle", "drive-through"}:
                rank += 40.0
            site_point, road_point = nearest_points(geom, road["geom"])
            connector = LineString([site_point, road_point]) if site_point.distance(road_point) > 0.5 else None
            if connector is not None:
                if any(connector.intersects(r) for r in rails) or any(connector.intersects(w) for w in water):
                    continue
                if any(h is not road and connector.intersects(h["geom"]) for h in hard):
                    continue
                crossings = sum(connector.crosses(b["geom"]) for b in
                                self.near(self.building_tree, self.buildings, connector, 0.0) if b["geom"] is not geom)
                rank += 150.0 * crossings
            distance = site_point.distance(road_point)
            if best is None or distance + rank < best[0]:
                best = (distance + rank, distance, road, road_point)
        if best is None:
            return None
        _, distance, road, point = best
        return {"point": point, "distance": distance, "road": road, "fallback": road["kind"] not in LOCAL_ROADS}

    def yard(self, building, entrance):
        """All slots around the building out to the largest buffer, with their distance to the building.

        Returns (slots, free): slots is a list of (x, y, heading, distance_to_building, in_block) sorted
        block-first, then nearest-to-entrance first.
        """
        geom = building["geom"]
        rect = geom.minimum_rotated_rectangle
        corners = list(rect.exterior.coords)[:4]
        edges = [(corners[i], corners[(i + 1) % 4]) for i in range(2)]
        (ax, ay), (bx, by) = max(edges, key=lambda e: math.dist(*e))
        angle = math.degrees(math.atan2(by - ay, bx - ax))  # long axis, counter-clockwise from +x
        origin = geom.centroid
        minx, miny, maxx, maxy = affinity.rotate(geom, -angle, origin=origin).bounds
        reach = BUFFERS[-1]
        region = geom.buffer(reach, join_style="mitre")
        zones = self.industrial_for(geom)
        if zones:
            region = region.intersection(unary_union(zones).buffer(5.0))
        obstacles = [b["geom"].buffer(1.5) for b in self.near(self.building_tree, self.buildings, region, 0.0)]
        for road in self.near(self.road_tree, self.roads, region, 20.0):
            obstacles.append(road["geom"].buffer(MAJOR_WIDTH.get(road["kind"], ROAD_CLEARANCE)))
        obstacles += [r.buffer(6.0) for r in self.near(self.rail_tree, self.rail, region, 10.0)]
        obstacles += self.near(self.water_tree, self.water, region, 0.0)
        free = region.difference(unary_union(obstacles)) if obstacles else region
        if free.is_empty:
            return [], None
        # The building's block: the face of the public street/rail network that contains it.
        block = None
        lines = self.barriers(region, 30.0)
        if lines:
            frame = shapely.box(*region.buffer(40.0).bounds).exterior
            faces = shapely.get_parts(shapely.polygonize([unary_union(lines + [frame])]))
            overlaps = [(face.intersection(geom).area, face) for face in faces if face.intersects(geom)]
            if overlaps:
                block = max(overlaps, key=lambda o: o[0])[1].buffer(0.5)
        free_rot = affinity.rotate(free, -angle, origin=origin)
        fx0, fy0, fx1, fy1 = free_rot.bounds
        xs = minx + SLOT_ACROSS / 2 + SLOT_ACROSS * np.arange(
            math.floor((fx0 - minx) / SLOT_ACROSS) - 1, math.ceil((fx1 - minx) / SLOT_ACROSS) + 1)
        # Rows start a half-aisle off the building's long sides so the first row faces its wall.
        ys = miny - SLOT_ALONG / 2 + SLOT_ALONG * np.arange(
            math.floor((fy0 - miny) / SLOT_ALONG) - 1, math.ceil((fy1 - miny) / SLOT_ALONG) + 2)
        gx, gy = np.meshgrid(xs, ys)
        gx, gy = gx.ravel(), gy.ravel()
        w, l = FOOTPRINT[0] / 2, FOOTPRINT[1] / 2
        shapely.prepare(free_rot)
        ok = shapely.contains(free_rot, shapely.box(gx - w, gy - l, gx + w, gy + l))
        gx, gy = gx[ok], gy[ok]
        if len(gx) == 0:
            return [], free
        theta = math.radians(angle)
        cos_t, sin_t = math.cos(theta), math.sin(theta)
        dx, dy = gx - origin.x, gy - origin.y
        px = origin.x + dx * cos_t - dy * sin_t
        py = origin.y + dx * sin_t + dy * cos_t
        # Nose towards the building's long axis: +y in the rotated frame if the slot is below it.
        nose = np.where(gy < origin.y, 1.0, -1.0)
        headings = (np.degrees(np.arctan2(-sin_t * nose, cos_t * nose)) + 360.0) % 360.0
        points = shapely.points(px, py)
        to_building = shapely.distance(geom, points)
        if block is not None:
            shapely.prepare(block)
            in_block = shapely.contains(block, points)
        else:
            in_block = np.ones(len(px), dtype=bool)
        to_entrance = np.hypot(px - entrance.x, py - entrance.y)
        order = np.lexsort((to_entrance, ~in_block))
        slots = [(float(px[i]), float(py[i]), float(headings[i]), float(to_building[i]), bool(in_block[i]))
                 for i in order]
        return slots, free


def compact_radius(slots, needed):
    """Distance from the building within which `needed` in-block slots fit (inf if they never do)."""
    distances = sorted(s[3] for s in slots if s[4])
    return distances[needed - 1] if len(distances) >= needed else math.inf


def choose(geo, radius, slots, min_slots, used):
    return (_choose(geo, geo.candidates(radius), slots, min_slots, used)
            or _choose(geo, geo.candidates(radius, relaxed=True), slots, min_slots, used))


def _choose(geo, candidates, slots, min_slots, used):
    best = None
    tried = 0
    for score, distance, in_industrial, building in candidates:
        if building["osm_id"] in used:
            continue
        entrance = geo.entrance(building["geom"])
        if entrance is None:
            continue
        tried += 1
        yard, free = geo.yard(building, entrance["point"])
        r = compact_radius(yard, min_slots)
        total = score + (5_000.0 if math.isinf(r) else 12.0 * max(0.0, r - 25.0))
        total += 2_000.0 if entrance["fallback"] else 0.0
        if best is None or total < best["total"]:
            best = {"building": building, "distance": distance, "in_industrial": in_industrial,
                    "entrance": entrance, "yard": yard[:slots], "free": free, "score": score,
                    "total": total, "compact": r}
        if tried >= CANDIDATES:
            break
    return best


def plot(path, geo, result):
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    from matplotlib.patches import Polygon as Patch

    building = result["building"]["geom"]
    yard = result["yard"]
    xs = [s[0] for s in yard[:200]] + [result["entrance"]["point"].x, building.centroid.x]
    ys = [s[1] for s in yard[:200]] + [result["entrance"]["point"].y, building.centroid.y]
    pad = 80.0
    box = shapely.box(min(xs) - pad, min(ys) - pad, max(xs) + pad, max(ys) + pad)
    fig, ax = plt.subplots(figsize=(9, 9), dpi=110)

    def fill(geom, **kw):
        for g in getattr(geom, "geoms", [geom]):
            if isinstance(g, Polygon):
                ax.add_patch(Patch(np.asarray(g.exterior.coords), closed=True, **kw))

    for zone in geo.near(geo.industrial_tree, geo.industrial, box, 0.0):
        fill(zone.intersection(box), facecolor="#efe3f7", edgecolor="#b48ad1", lw=0.6)
    if result["free"] is not None:
        fill(result["free"].intersection(box), facecolor="#e6f4e6", edgecolor="none")
    for b in geo.near(geo.building_tree, geo.buildings, box, 0.0):
        fill(b["geom"], facecolor="#c9c9c9", edgecolor="#8a8a8a", lw=0.4)
    fill(building, facecolor="#f4b6b6", edgecolor="#c0392b", lw=1.6)
    colors = {"motorway": "#d35400", "trunk": "#e67e22", "primary": "#f39c12", "secondary": "#f1c40f"}
    for road in geo.near(geo.road_tree, geo.roads, box, 0.0):
        g = road["geom"].intersection(box)
        for part in getattr(g, "geoms", [g]):
            if isinstance(part, LineString) and not part.is_empty:
                major = road["kind"] in colors
                ax.plot(*part.xy, color=colors.get(road["kind"], "#555"), lw=3 if major else 1.2, zorder=3)
    for rail in geo.near(geo.rail_tree, geo.rail, box, 0.0):
        g = rail.intersection(box)
        for part in getattr(g, "geoms", [g]):
            if isinstance(part, LineString) and not part.is_empty:
                ax.plot(*part.xy, color="#333", lw=1, ls="--", zorder=3)
    for i, (x, y, heading, _, _) in enumerate(yard):
        rad = math.radians(heading)
        dx, dy = math.sin(rad) * 2.6, math.cos(rad) * 2.6
        ax.plot([x - dx, x + dx], [y - dy, y + dy], color="#1f6fd1" if i < 160 else "#9fbde6", lw=2.2, zorder=4,
                solid_capstyle="butt")
    entrance = result["entrance"]["point"]
    ax.plot(entrance.x, entrance.y, marker="*", ms=18, color="#e8114b", zorder=5)
    ax.set_xlim(box.bounds[0], box.bounds[2])
    ax.set_ylim(box.bounds[1], box.bounds[3])
    ax.set_aspect("equal")
    road = result["entrance"]["road"]
    b = result["building"]
    ax.set_title(f"{geo.hub['name']}: {b['osm_id']} {b['kind']} {b['name'] or ''}\n"
                 f"{result['distance'] / 1000:.1f} km from hub · entrance {road['kind']} "
                 f"{road['name'] or ''} · {len(yard)} slots, first 160 within {result['compact']:.0f} m (dark)", fontsize=10)
    fig.tight_layout()
    fig.savefig(path)
    plt.close(fig)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--pbf", type=Path, default=Path("data/osm/australia-latest.osm.pbf"))
    parser.add_argument("--hubs", type=Path, default=Path("sim/data/hubs.json"))
    parser.add_argument("--out", type=Path, default=Path("data/osm/depot-sites.json"))
    parser.add_argument("--slots", type=int, default=320, help="Minimum yard slots per depot")
    parser.add_argument("--min-slots", type=int, default=160,
                        help="Slots that must fit compactly in the depot's own block when ranking sites")
    parser.add_argument("--radius", type=float, default=6_000.0, help="Max site distance from the hub (m)")
    parser.add_argument("--only", help="Comma-separated hub names to process (debugging)")
    parser.add_argument("--allow-missing", action="store_true", help="Write the output even if a hub has no site")
    parser.add_argument("--plots", type=Path, help="Write a PNG per hub to this directory")
    parser.add_argument("--locations", default="flex_mem",
                        help="pyosmium node location storage (flex_mem, or e.g. sparse_file_array,PATH for low RAM)")
    args = parser.parse_args()

    hubs = json.loads(args.hubs.read_text())
    if args.only:
        wanted = {name.strip() for name in args.only.split(",")}
        unknown = wanted - {hub["name"] for hub in hubs}
        if unknown:
            parser.error(f"unknown hubs: {', '.join(sorted(unknown))}")
        hubs = [hub for hub in hubs if hub["name"] in wanted]
    margin = args.radius * RELAXED_RADIUS + max(BUFFERS) + MAX_ENTRANCE_M
    raw, seen = collect(args.pbf, hubs, margin, args.locations)
    print(f"Scanned {seen:,} tagged OSM ways/areas for {len(hubs)} hubs", flush=True)
    if args.plots:
        args.plots.mkdir(parents=True, exist_ok=True)

    sites, missing, used = [], [], set()
    for hub in sorted(hubs, key=lambda h: h["id"]):
        geo = HubGeometry(hub, raw.pop(hub["id"]))
        result = choose(geo, args.radius, args.slots, args.min_slots, used)
        if result is None:
            missing.append(hub["name"])
            print(f"{hub['id']:2d} {hub['name']}: NO SITE ({len(geo.buildings):,} buildings, "
                  f"{len(geo.industrial)} industrial areas, {len(geo.roads):,} roads in range)", flush=True)
            continue
        building, entrance = result["building"], result["entrance"]
        used.add(building["osm_id"])
        lonlat = geo.proj.lonlat
        site = lonlat(building["geom"].centroid.x, building["geom"].centroid.y)
        door = lonlat(entrance["point"].x, entrance["point"].y)
        yard = []
        for x, y, heading, _, _ in result["yard"]:
            lon, lat = lonlat(x, y)
            yard.append({"lon": round(lon, 7), "lat": round(lat, 7), "heading": round(heading, 1)})
        sites.append({
            "hub_id": hub["id"], "hub": hub["name"], "osm_id": building["osm_id"], "name": building["name"],
            "site": {"lon": round(site[0], 7), "lat": round(site[1], 7)},
            "entrance": {"lon": round(door[0], 7), "lat": round(door[1], 7)},
            "yard": yard,
        })
        road = entrance["road"]
        warn = []
        if entrance["fallback"]:
            warn.append(f"WARNING entrance on {road['kind']} road")
        if len(yard) < args.slots:
            warn.append(f"WARNING only {len(yard)} of {args.slots} slots")
        if not result["in_industrial"]:
            warn.append("not in landuse=industrial")
        print(f"{hub['id']:2d} {hub['name']}: {building['osm_id']} {building['kind']} "
              f"{building['name'] or '(unnamed)'}, {building['geom'].area:,.0f} m², "
              f"{result['distance'] / 1000:.2f} km from hub; entrance {entrance['distance']:.0f} m away on "
              f"{road['kind']} {road['name'] or '(unnamed)'}; {len(yard)} slots, {args.min_slots} within "
              f"{result['compact']:.0f} m in-block"
              + (f" [{'; '.join(warn)}]" if warn else ""), flush=True)
        if args.plots:
            plot(args.plots / f"{hub['id']:02d}-{hub['name'].replace(' ', '_')}.png", geo, result)

    if missing and not args.allow_missing:
        print(f"No depot site for: {', '.join(missing)}", file=sys.stderr)
        sys.exit(1)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    partial = args.out.with_suffix(".partial")
    partial.write_text(json.dumps(sites, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    partial.replace(args.out)
    print(f"Depots: {len(sites)} sites → {args.out}" + (f" (missing: {', '.join(missing)})" if missing else ""))


if __name__ == "__main__":
    main()
