use crate::model::{Point, RoadId, VehicleType};
use crate::speed_limits::SpeedLimits;
use anyhow::{Context, Result, bail, ensure};
use lru::LruCache;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapped {
    pub point: Point,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Segment {
    pub a: Point,
    pub b: Point,
    pub length: f32,
    pub bearing: f32,
    pub profile_speed: f32,
    pub speed_limit_kmh: Option<u8>,
    pub end_speed: f32,
    pub signal: bool,
    pub road: RoadId,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Route {
    pub segments: Vec<Segment>,
    pub duration: f32,
}

pub struct RoadNames(RwLock<Names>);

struct Names {
    ids: HashMap<Arc<str>, RoadId>,
    labels: Vec<Arc<str>>,
}

impl RoadNames {
    pub(crate) fn new() -> Self {
        let empty: Arc<str> = Arc::from("");
        Self(RwLock::new(Names {
            ids: HashMap::from([(empty.clone(), 0)]),
            labels: vec![empty],
        }))
    }

    pub(crate) fn intern(&self, name: &str) -> RoadId {
        if let Some(&id) = self.0.read().ids.get(name) {
            return id;
        }
        let mut names = self.0.write();
        if let Some(&id) = names.ids.get(name) {
            return id;
        }
        let label: Arc<str> = Arc::from(name);
        let id = names.labels.len() as RoadId;
        names.ids.insert(label.clone(), id);
        names.labels.push(label);
        id
    }

    pub fn labels(&self) -> Vec<Arc<str>> {
        self.0.read().labels.clone()
    }
}

const SHARDS: usize = 16;
pub(crate) type Key = [u64; 4];

pub(crate) fn route_key(origin: &Snapped, destination: &Snapped) -> Key {
    let a = origin.point;
    let b = destination.point;
    [
        a.lon.to_bits(),
        a.lat.to_bits(),
        b.lon.to_bits(),
        b.lat.to_bits(),
    ]
}

pub(crate) fn detour_budget(kind: VehicleType) -> f32 {
    if kind == VehicleType::Truck {
        9000.0
    } else {
        6000.0
    }
}

impl Route {
    pub(crate) fn distance(&self) -> f32 {
        self.segments.iter().map(|seg| seg.length).sum()
    }
}

/// A leg could not be routed. In live mode every routing failure is turned into this error, which
/// the vehicle handles itself (skip the visit or park) instead of stopping the whole fleet.
#[derive(Debug)]
pub struct RouteMissing {
    pub origin: Point,
    pub destination: Point,
}

impl std::fmt::Display for RouteMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no route {:?} -> {:?}", self.origin, self.destination)
    }
}

impl std::error::Error for RouteMissing {}

pub fn is_missing(error: &anyhow::Error) -> bool {
    error.downcast_ref::<RouteMissing>().is_some()
}

/// One OSRM `nearest` candidate with the mapped or estimated limit of its road segment.
#[derive(Clone, Debug)]
pub struct NearRoad {
    pub snapped: Snapped,
    pub distance: f64,
    pub name: String,
    pub limit_kmh: Option<u8>,
}

pub trait RouteLookup: Sync {
    fn route(&self, origin: &Snapped, destination: &Snapped) -> Result<Arc<Route>>;
    fn detour(
        &self,
        from: &Snapped,
        station: &Snapped,
        to: &Snapped,
    ) -> Result<Option<(Arc<Route>, Arc<Route>)>>;
}
type Entry = Arc<Mutex<Option<Arc<Route>>>>;
type Shard = Mutex<LruCache<Key, Entry>>;

pub struct Router {
    root: String,
    agent: ureq::Agent,
    cache: [Shard; SHARDS],
    hits: AtomicU64,
    misses: AtomicU64,
    retries: AtomicU64,
    limits: Arc<SpeedLimits>,
    pub names: Arc<RoadNames>,
}

pub struct Routers {
    pub car: Router,
    pub truck: Router,
}

impl Routers {
    pub fn new(car: Router, mut truck: Router) -> Self {
        truck.names = Arc::clone(&car.names);
        Self { car, truck }
    }

    pub fn for_vehicle(&self, kind: VehicleType) -> &Router {
        match kind {
            VehicleType::Truck => &self.truck,
            VehicleType::Van | VehicleType::Ute => &self.car,
        }
    }
}

impl Router {
    pub fn new(root: String, capacity: usize, workers: usize) -> Self {
        Self::with_speed_limits(root, capacity, workers, Arc::default())
    }

    pub fn with_speed_limits(
        root: String,
        capacity: usize,
        workers: usize,
        limits: Arc<SpeedLimits>,
    ) -> Self {
        Self {
            root: root.trim_end_matches('/').to_owned(),
            agent: ureq::Agent::config_builder()
                .proxy(None)
                .max_idle_connections(workers)
                .max_idle_connections_per_host(workers)
                .max_idle_age(Duration::from_secs(1))
                .timeout_global(Some(Duration::from_secs(30)))
                .build()
                .into(),
            cache: std::array::from_fn(|_| {
                Mutex::new(LruCache::new(
                    NonZeroUsize::new(capacity.div_ceil(SHARDS).max(1)).unwrap(),
                ))
            }),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            retries: AtomicU64::new(0),
            limits,
            names: Arc::new(RoadNames::new()),
        }
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.hits.load(Relaxed), self.misses.load(Relaxed))
    }

    pub fn transport_retries(&self) -> u64 {
        self.retries.load(Relaxed)
    }

    fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.root);
        let request = |fresh| -> std::result::Result<T, ureq::Error> {
            let builder = self.agent.get(&url);
            let builder = if fresh {
                builder.config().max_idle_age(Duration::ZERO).build()
            } else {
                builder
            };
            builder
                .call()?
                .body_mut()
                .with_config()
                .limit(32 * 1024 * 1024)
                .read_json()
        };
        let result = match request(false) {
            Err(error) if disconnected(&error) => {
                self.retries.fetch_add(1, Relaxed);
                request(true)
            }
            result => result,
        };
        result.with_context(|| format!("OSRM request {}", path.split('?').next().unwrap_or(path)))
    }

    pub fn nearest(&self, point: Point) -> Result<(Snapped, f64, String)> {
        #[derive(Deserialize)]
        struct Response {
            code: String,
            waypoints: Vec<Waypoint>,
        }
        #[derive(Deserialize)]
        struct Waypoint {
            location: [f64; 2],
            distance: f64,
            #[serde(default)]
            name: String,
        }
        let path = format!(
            "/nearest/v1/driving/{:.6},{:.6}?number=1",
            point.lon, point.lat
        );
        let response: Response = self.get(&path)?;
        ensure!(response.code == "Ok", "nearest: {}", response.code);
        let hit = response
            .waypoints
            .into_iter()
            .next()
            .context("nearest returned no waypoint")?;
        Ok((
            Snapped {
                point: Point {
                    lon: hit.location[0],
                    lat: hit.location[1],
                },
            },
            hit.distance,
            hit.name,
        ))
    }

    /// Up to `number` nearest road segments, nearest first, each with its speed limit when the
    /// segment's OSM node pair is in the speed-limit index (either direction; the faster wins).
    pub fn nearest_roads(&self, point: Point, number: usize) -> Result<Vec<NearRoad>> {
        #[derive(Deserialize)]
        struct Response {
            code: String,
            waypoints: Vec<Waypoint>,
        }
        #[derive(Deserialize)]
        struct Waypoint {
            location: [f64; 2],
            distance: f64,
            #[serde(default)]
            name: String,
            #[serde(default)]
            nodes: Vec<serde_json::Value>,
        }
        let path = format!(
            "/nearest/v1/driving/{:.6},{:.6}?number={}",
            point.lon,
            point.lat,
            number.max(1)
        );
        let response: Response = self.get(&path)?;
        ensure!(response.code == "Ok", "nearest: {}", response.code);
        ensure!(
            !response.waypoints.is_empty(),
            "nearest returned no waypoint"
        );
        Ok(response
            .waypoints
            .into_iter()
            .map(|hit| {
                let nodes: Vec<u64> = hit
                    .nodes
                    .iter()
                    .filter_map(serde_json::Value::as_u64)
                    .collect();
                let limit_kmh = match nodes[..] {
                    [a, b] if a != 0 && b != 0 => [self.limits.get(a, b), self.limits.get(b, a)]
                        .into_iter()
                        .flatten()
                        .max(),
                    _ => None,
                };
                NearRoad {
                    snapped: Snapped {
                        point: Point {
                            lon: hit.location[0],
                            lat: hit.location[1],
                        },
                    },
                    distance: hit.distance,
                    name: hit.name,
                    limit_kmh,
                }
            })
            .collect())
    }

    pub fn reachable_roundtrip(&self, depot: &Snapped, stops: &[Snapped]) -> Result<Vec<bool>> {
        #[derive(Deserialize)]
        struct Table {
            code: String,
            durations: Vec<Vec<Option<f64>>>,
        }
        let origin = depot.point;
        let mut path = format!("/table/v1/driving/{:.6},{:.6}", origin.lon, origin.lat);
        for stop in stops {
            write!(&mut path, ";{:.6},{:.6}", stop.point.lon, stop.point.lat)?;
        }
        path.push_str("?annotations=duration&radiuses=5");
        for _ in stops {
            path.push_str(";5");
        }
        let outward: Table = self.get(&format!("{path}&sources=0"))?;
        let inward: Table = self.get(&format!("{path}&destinations=0"))?;
        ensure!(
            outward.code == "Ok"
                && inward.code == "Ok"
                && outward.durations.len() == 1
                && outward.durations[0].len() == stops.len() + 1
                && inward.durations.len() == stops.len() + 1,
            "invalid OSRM round-trip table"
        );
        Ok(outward.durations[0][1..]
            .iter()
            .zip(&inward.durations[1..])
            .map(|(out, back)| out.is_some() && back.first().is_some_and(Option::is_some))
            .collect())
    }

    pub fn route(&self, origin: &Snapped, destination: &Snapped) -> Result<Arc<Route>> {
        let key = route_key(origin, destination);
        let hash = key[0].rotate_left(13) ^ key[1].rotate_left(7) ^ key[2] ^ key[3].rotate_left(29);
        let shard = &self.cache[(hash ^ (hash >> 32)) as usize % SHARDS];
        let entry = {
            let mut cache = shard.lock();
            cache
                .get_or_insert(key, || Arc::new(Mutex::new(None)))
                .clone()
        };
        let mut state = entry.lock();
        if let Some(route) = &*state {
            self.hits.fetch_add(1, Relaxed);
            return Ok(route.clone());
        }
        self.misses.fetch_add(1, Relaxed);
        let route = Arc::new(self.fetch(origin, destination)?);
        *state = Some(route.clone());
        Ok(route)
    }

    pub fn detour(
        &self,
        from: &Snapped,
        station: &Snapped,
        to: &Snapped,
    ) -> Result<Option<(Arc<Route>, Arc<Route>)>> {
        #[derive(Deserialize)]
        struct Table {
            code: String,
            durations: Vec<Vec<Option<f32>>>,
        }
        let (a, b, c) = (from.point, station.point, to.point);
        let path = format!(
            "/table/v1/driving/{:.6},{:.6};{:.6},{:.6};{:.6},{:.6}?sources=0;1&destinations=1;2&annotations=duration&radiuses=5;5;5",
            a.lon, a.lat, b.lon, b.lat, c.lon, c.lat
        );
        let table: Table = self.get(&path)?;
        ensure!(
            table.code == "Ok"
                && table.durations.len() == 2
                && table.durations.iter().all(|row| row.len() == 2),
            "invalid OSRM detour table"
        );
        if table.durations[0][0].is_none() || table.durations[1][1].is_none() {
            return Ok(None);
        }
        Ok(Some((self.route(from, station)?, self.route(station, to)?)))
    }

    fn fetch(&self, origin: &Snapped, destination: &Snapped) -> Result<Route> {
        let a = origin.point;
        let b = destination.point;
        let path = format!(
            "/route/v1/driving/{:.6},{:.6};{:.6},{:.6}?overview=full&geometries=polyline6&annotations=duration,distance,speed,nodes&steps=true&radiuses=5;5",
            a.lon, a.lat, b.lon, b.lat
        );
        let result: RouteResponse = self.get(&path)?;
        ensure!(result.code == "Ok", "route: {}", result.code);
        let route = result.routes.into_iter().next().context("no OSRM route")?;
        let duration = route.duration;
        let points = decode_polyline(&route.geometry)?;
        ensure!(points.len() > 1, "OSRM route has no geometry edges");
        ensure!(
            points[0].distance(a) < 6.0 && points[points.len() - 1].distance(b) < 6.0,
            "OSRM route does not match snapped endpoints: ({a:?}) to ({b:?})"
        );
        let leg = route.legs.into_iter().next().context("no OSRM leg")?;
        let nodes = (leg.annotation.nodes.len() == points.len()).then_some(&leg.annotation.nodes);
        let edges = points.len() - 1;
        ensure!(
            leg.annotation.speed.len() == edges
                && leg.annotation.distance.len() == edges
                && leg.annotation.duration.len() == edges,
            "OSRM geometry/annotation length mismatch"
        );
        let mut segments = Vec::with_capacity(edges);
        let mut edge = 0;
        for step in leg
            .steps
            .into_iter()
            .filter(|step| step.maneuver.kind != "arrive")
        {
            let edges_in_step = polyline_point_count(&step.geometry).saturating_sub(1);
            let road = self.names.intern(&step.name);
            for _ in 0..edges_in_step {
                ensure!(edge < edges, "OSRM steps exceed overview");
                let start = points[edge];
                let end = points[edge + 1];
                let length = start.distance(end) as f32;
                let speed = leg.annotation.speed[edge];
                let fallback =
                    leg.annotation.distance[edge] / leg.annotation.duration[edge].max(0.1);
                let speed_limit_kmh = nodes.and_then(|n| self.limits.get(n[edge], n[edge + 1]));
                edge += 1;
                if length < 0.01 {
                    continue;
                }
                segments.push(Segment {
                    a: start,
                    b: end,
                    length,
                    bearing: start.bearing(end),
                    profile_speed: (if speed > 0.0 { speed } else { fallback }).clamp(3.0, 36.1),
                    speed_limit_kmh,
                    end_speed: 0.0,
                    signal: false,
                    road,
                });
            }
        }
        ensure!(edge == edges && !segments.is_empty(), "invalid OSRM steps");
        let mut distance_since_signal = f32::INFINITY;
        for i in 0..segments.len() - 1 {
            let (head, tail) = segments.split_at_mut(i + 1);
            let cur = &mut head[i];
            let next = &tail[0];
            distance_since_signal += cur.length;
            let turn = (cur.bearing - next.bearing + 540.0).rem_euclid(360.0) - 180.0;
            let corner_speed: f32 = match turn.abs() {
                d if d >= 110.0 => 3.8,
                d if d >= 75.0 => 5.6,
                d if d >= 45.0 => 9.0,
                d if d >= 25.0 => 14.0,
                _ => 38.0,
            };
            let junction = cur.road != 0 && next.road != 0 && cur.road != next.road;
            let location_hash = cur.b.lon.to_bits() ^ cur.b.lat.to_bits().rotate_left(7);
            cur.signal = junction
                && distance_since_signal > 650.0
                && cur.profile_speed < 19.5
                && next.profile_speed < 19.5
                && (location_hash % 7 == 0);
            if cur.signal {
                distance_since_signal = 0.0;
            }
            cur.end_speed = if cur.signal {
                0.0
            } else {
                let speed = next
                    .speed_limit_kmh
                    .map_or(next.profile_speed, |v| f32::from(v) / 3.6);
                corner_speed.min(speed * 1.12)
            };
        }
        for i in (0..segments.len() - 1).rev() {
            let next = &segments[i + 1];
            let approach = (next.end_speed.powi(2) + 4.0 * next.length).sqrt();
            segments[i].end_speed = segments[i].end_speed.min(approach);
        }
        Ok(Route { segments, duration })
    }
}

impl RouteLookup for Router {
    fn route(&self, origin: &Snapped, destination: &Snapped) -> Result<Arc<Route>> {
        self.route(origin, destination)
    }

    fn detour(
        &self,
        from: &Snapped,
        station: &Snapped,
        to: &Snapped,
    ) -> Result<Option<(Arc<Route>, Arc<Route>)>> {
        self.detour(from, station, to)
    }
}

fn disconnected(error: &ureq::Error) -> bool {
    let kind = match error {
        ureq::Error::Io(error) => Some(error.kind()),
        ureq::Error::Json(error) => error.io_error_kind(),
        _ => None,
    };
    matches!(
        kind,
        Some(
            ErrorKind::UnexpectedEof
                | ErrorKind::ConnectionReset
                | ErrorKind::BrokenPipe
                | ErrorKind::ConnectionAborted
        )
    )
}

#[derive(Deserialize)]
struct RouteResponse {
    code: String,
    routes: Vec<ApiRoute>,
}

#[derive(Deserialize)]
struct ApiRoute {
    geometry: String,
    duration: f32,
    legs: Vec<ApiLeg>,
}

#[derive(Deserialize)]
struct ApiLeg {
    annotation: ApiAnnotation,
    steps: Vec<ApiStep>,
}

#[derive(Deserialize)]
struct ApiAnnotation {
    nodes: Vec<u64>,
    speed: Vec<f32>,
    distance: Vec<f32>,
    duration: Vec<f32>,
}

#[derive(Deserialize)]
struct ApiStep {
    name: String,
    geometry: String,
    maneuver: ApiManeuver,
}

#[derive(Deserialize)]
struct ApiManeuver {
    #[serde(rename = "type")]
    kind: String,
}

fn polyline_point_count(encoded: &str) -> usize {
    encoded.bytes().filter(|b| *b < 95).count() / 2
}

fn decode_polyline(encoded: &str) -> Result<Vec<Point>> {
    fn component(bytes: &mut impl Iterator<Item = u8>) -> Result<i64> {
        let mut value = 0u64;
        for shift in (0..60).step_by(5) {
            let byte = bytes.next().context("truncated polyline")?;
            ensure!((63..=126).contains(&byte), "invalid polyline");
            let n = byte - 63;
            value |= u64::from(n & 31) << shift;
            if n < 32 {
                return Ok((value >> 1) as i64 ^ -(value as i64 & 1));
            }
        }
        bail!("polyline component overflow")
    }
    let mut points = Vec::with_capacity(polyline_point_count(encoded));
    let mut bytes = encoded.bytes().peekable();
    let (mut lat, mut lon) = (0, 0);
    while bytes.peek().is_some() {
        lat += component(&mut bytes)?;
        lon += component(&mut bytes)?;
        points.push(Point {
            lat: lat as f64 / 1e6,
            lon: lon as f64 / 1e6,
        });
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    #[test]
    fn dispatches_by_vehicle_kind_and_shares_road_names() {
        let routers = Routers::new(
            Router::new("car".into(), 16, 1),
            Router::new("truck".into(), 16, 1),
        );
        assert_eq!(routers.for_vehicle(VehicleType::Truck).root, "truck");
        assert_eq!(routers.for_vehicle(VehicleType::Van).root, "car");
        assert_eq!(routers.for_vehicle(VehicleType::Ute).root, "car");
        let road = routers.truck.names.intern("Test road");
        assert_eq!(
            routers.car.names.labels()[road as usize].as_ref(),
            "Test road"
        );
    }
    use super::*;

    #[test]
    fn polyline6_coordinates_and_invalid_components() {
        let route = decode_polyline("??ACBD").unwrap();
        assert_eq!(route[0], Point { lat: 0.0, lon: 0.0 });
        assert_eq!(
            route[1],
            Point {
                lat: 0.000001,
                lon: 0.000002
            }
        );
        assert_eq!(
            route[2],
            Point {
                lat: -0.000001,
                lon: -0.000001
            }
        );
        assert!(decode_polyline("").unwrap().is_empty());
        assert!(decode_polyline("??_").is_err());
        assert!(decode_polyline("a").is_err());
    }

    #[test]
    fn retries_an_osrm_read_when_the_connection_drops() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let router = Router::new(format!("http://{}", listener.local_addr().unwrap()), 16, 1);
        let serve = std::thread::spawn(move || {
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut input = BufReader::new(&stream);
                let mut line = String::new();
                while input.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                    line.clear();
                }
                if i == 1 {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n42",
                        )
                        .unwrap();
                }
            }
        });
        assert_eq!(router.get::<u32>("/").unwrap(), 42);
        assert_eq!(router.transport_retries(), 1);
        serve.join().unwrap();
    }
}
