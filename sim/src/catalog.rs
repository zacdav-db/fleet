use crate::fuel::{FuelCatalog, FuelStation};
use crate::model::{Driver, Point, StopId, Vehicle, VehicleType};
use crate::routing::{Router, Routers, Snapped};
use anyhow::{Context, Result, ensure};
use chrono_tz::Tz;
use rand::{Rng, SeedableRng, seq::SliceRandom};
use rand_chacha::ChaCha8Rng;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Clone, Serialize, Deserialize)]
pub struct Stop {
    pub name: String,
    pub snapped: Snapped,
    pub truck: Option<Snapped>,
}

impl Stop {
    pub fn for_vehicle(&self, kind: VehicleType) -> Option<&Snapped> {
        match kind {
            VehicleType::Truck => self.truck.as_ref(),
            VehicleType::Van | VehicleType::Ute => Some(&self.snapped),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Depot {
    pub id: StopId,
    pub state: String,
    pub zone: Tz,
    pub customers: Vec<StopId>,
    /// Depot marker: the warehouse chosen by osm_depots.py. Routing starts at the stop's entrance.
    pub site: Point,
    /// Off-road parking bays, nearest the entrance first.
    pub yard: Vec<YardSlot>,
    /// Vehicle IDs that park here, in bay order (home vehicles, then visiting trucks).
    pub parking: Vec<u32>,
}

#[derive(Serialize, Deserialize)]
pub struct Catalog {
    pub depots: Vec<Depot>,
    pub stops: Vec<Stop>,
    pub vehicles: Vec<Vehicle>,
    pub drivers: Vec<Driver>,
    pub fuel: FuelCatalog,
}

/// One depot hub from `data/hubs.json` (shared with osm_depots.py, which finds each hub's site).
#[derive(Debug, Deserialize)]
struct Hub {
    id: usize,
    name: String,
    state: String,
    zone: String,
    /// Only used by fleets of 3,000+ vehicles.
    expanded_fleet_only: bool,
}

fn hubs() -> &'static [Hub] {
    static HUBS: OnceLock<Vec<Hub>> = OnceLock::new();
    HUBS.get_or_init(|| {
        let hubs: Vec<Hub> =
            serde_json::from_str(include_str!("../data/hubs.json")).expect("valid data/hubs.json");
        let legacy = hubs.iter().take_while(|h| !h.expanded_fleet_only).count();
        assert!(
            hubs.iter().enumerate().all(|(i, h)| h.id == i)
                && hubs[legacy..].iter().all(|h| h.expanded_fleet_only),
            "data/hubs.json must list hubs by id with expanded-fleet hubs last"
        );
        hubs
    })
}

/// Hubs used by fleets below 3,000 vehicles.
fn legacy_hubs() -> usize {
    hubs().iter().filter(|h| !h.expanded_fleet_only).count()
}

/// A real depot site from osm_depots.py: the warehouse marker, the road entrance used for routing,
/// and off-road parking bays ordered nearest the entrance first.
#[derive(Clone, Debug, Deserialize)]
pub struct DepotSite {
    pub hub_id: usize,
    #[serde(default)]
    pub hub: String,
    pub site: Point,
    pub entrance: Point,
    pub yard: Vec<YardSlot>,
}

impl DepotSite {
    pub fn load(path: &Path) -> Result<Vec<Self>> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        serde_json::from_reader(BufReader::new(file))
            .with_context(|| format!("parse {}", path.display()))
    }
}

/// A parking bay in a depot yard; `heading` is the parked orientation (degrees from north).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct YardSlot {
    pub lon: f64,
    pub lat: f64,
    #[serde(default)]
    pub heading: f32,
}

impl YardSlot {
    pub fn point(&self) -> Point {
        Point {
            lon: self.lon,
            lat: self.lat,
        }
    }
}

const REST_STOPS: &[(&str, f64, f64)] = &[
    ("Gundagai service area", 148.08985, -35.04684),
    ("Coffs Harbour service area", 153.08851, -30.31246),
    ("Keith service area", 140.35683, -36.09959),
    ("Southern Cross service area", 119.32686, -31.22958),
    ("Ayr service area", 147.40169, -19.58359),
    ("Bowen service area", 148.22025, -20.02743),
    ("Sarina service area", 149.21873, -21.42399),
    ("Tarcutta service area", 147.74045, -35.27600),
    ("Taree service area", 152.46543, -31.91990),
    ("Ballina service area", 153.53495, -28.86327),
    ("Horsham service area", 142.19169, -36.73112),
    ("Merredin service area", 118.27149, -31.48207),
    ("Euroa service area", 145.54914, -36.76912),
];

const LINE_HAUL: &[&[StopId]] = &[
    &[0, 18, 13, 1],
    &[2, 27, 19, 26, 0],
    &[4, 20, 28, 1],
    &[3, 29, 21, 14],
    &[10, 22, 23, 24, 17],
    &[5, 15],
    &[6, 16],
    &[7, 25, 12],
    &[8, 26, 19, 27, 2],
    &[9, 30, 13],
    &[11, 2],
];

const EXTRA_LINE_HAUL: &[&[StopId]] = &[
    &[18, 20],
    &[19, 8],
    &[20, 0],
    &[21, 12],
    &[22, 1],
    &[23, 24],
    &[24, 9],
    &[25, 2],
    &[26, 10],
    &[27, 3],
    &[28, 4],
    &[29, 15],
];

fn corridor(
    vehicle: u32,
    hub_count: usize,
) -> impl DoubleEndedIterator<Item = StopId> + ExactSizeIterator {
    let extra = hub_count - legacy_hubs();
    let index = (vehicle as usize / 5)
        % (LINE_HAUL.len() + if extra > 0 { EXTRA_LINE_HAUL.len() } else { 0 });
    let legacy = index < LINE_HAUL.len();
    let stops = if legacy {
        LINE_HAUL[index]
    } else {
        EXTRA_LINE_HAUL[index - LINE_HAUL.len()]
    };
    stops.iter().copied().map(move |id| {
        if legacy && id as usize >= legacy_hubs() {
            id + extra as StopId
        } else {
            id
        }
    })
}

impl Catalog {
    /// Builds depots at their real sites (routing from each site's road entrance), customers,
    /// truck rest stops and the fleet. `sites` must cover every hub the fleet size uses.
    pub fn build(
        routers: &Routers,
        count: u32,
        seed: u64,
        year: i32,
        sites: &[DepotSite],
    ) -> Result<Self> {
        let active = &hubs()[..hub_count(count)];
        let site_for = |id: usize| sites.iter().find(|s| s.hub_id == id);
        let missing: Vec<&str> = active
            .iter()
            .filter(|hub| site_for(hub.id).is_none())
            .map(|hub| hub.name.as_str())
            .collect();
        ensure!(
            missing.is_empty(),
            "depot sites missing for hubs: {}",
            missing.join(", ")
        );
        for hub in active {
            let site = site_for(hub.id).unwrap();
            ensure!(
                site.hub.is_empty() || site.hub == hub.name,
                "depot site for hub {} is labelled {:?}, expected {:?}",
                hub.id,
                site.hub,
                hub.name
            );
        }
        let snapped_hubs: Vec<Stop> = active
            .par_iter()
            .map(|hub| snap_depot(routers, &hub.name, site_for(hub.id).unwrap()))
            .collect::<Result<_>>()?;
        let rests: Vec<Stop> = REST_STOPS
            .par_iter()
            .map(|(name, lon, lat)| snap_rest_stop(routers, name, *lon, *lat))
            .collect::<Result<_>>()?;
        let mut depots: Vec<_> = active
            .iter()
            .map(|hub| -> Result<Depot> {
                let site = site_for(hub.id).unwrap();
                Ok(Depot {
                    id: hub.id as StopId,
                    state: hub.state.clone(),
                    zone: hub
                        .zone
                        .parse()
                        .map_err(|e| anyhow::anyhow!("hub {} zone: {e}", hub.name))?,
                    customers: Vec::new(),
                    site: site.site,
                    yard: site.yard.clone(),
                    parking: Vec::new(),
                })
            })
            .collect::<Result<_>>()?;
        let mut stops = snapped_hubs;
        stops.extend(rests);
        let pools: Vec<Vec<Stop>> = depots
            .par_iter()
            .map(|depot| {
                let origin = &stops[depot.id as usize];
                customer_pool(&routers.car, origin, depot.id, seed)
            })
            .collect::<Result<_>>()?;
        for (depot, pool) in depots.iter_mut().zip(pools) {
            let start = stops.len() as StopId;
            depot.customers = (start..start + pool.len() as StopId).collect();
            stops.extend(pool);
        }
        let (vehicles, drivers) = fleet(count, seed, year);
        assign_parking(&mut depots, &vehicles);
        Ok(Self {
            depots,
            stops,
            vehicles,
            drivers,
            fuel: FuelCatalog::default(),
        })
    }

    pub fn add_fuel(&mut self, stations: Vec<FuelStation>, routers: &Routers) -> Result<()> {
        let (fuel, positions) = FuelCatalog::snap(stations, self.stops.len() as StopId, routers)?;
        self.stops.extend(fuel.stations.iter().zip(positions).map(
            |(station, (snapped, truck, road))| Stop {
                name: station.stop_label(&road),
                snapped,
                truck,
            },
        ));
        self.fuel = fuel;
        Ok(())
    }

    pub fn stop(&self, id: StopId) -> &Stop {
        &self.stops[id as usize]
    }

    pub fn is_depot(&self, id: StopId) -> bool {
        (id as usize) < self.depots.len()
    }

    /// Where a depot is drawn and geofenced.
    pub fn depot_site(&self, id: StopId) -> Point {
        self.depots[id as usize].site
    }

    /// Geofence radius around a depot site that always contains the road entrance.
    pub fn geofence_radius(&self, id: StopId, kind: VehicleType) -> f64 {
        let site = self.depot_site(id);
        let entrance = self
            .stop(id)
            .for_vehicle(kind)
            .map_or(site, |snap| snap.point);
        (site.distance(entrance) + 30.0).max(125.0)
    }

    /// The vehicle's parking bay at a depot it parks at (trucks passing through have none).
    pub fn yard_slot(&self, vehicle: u32, depot: StopId) -> Option<&YardSlot> {
        let depot = self.depots.get(depot as usize)?;
        if depot.yard.is_empty() {
            return None;
        }
        let index = depot.parking.iter().position(|&id| id == vehicle)?;
        Some(&depot.yard[index % depot.yard.len()])
    }

    pub fn line_haul(&self, vehicle: u32, home: StopId, current: StopId) -> Vec<StopId> {
        let corridor = corridor(vehicle, self.depots.len());
        if current == home {
            corridor.skip(1).collect()
        } else {
            corridor.rev().skip(1).collect()
        }
    }
}

/// Gives each vehicle a stable bay at every depot it parks at: home vehicles in ID order, then
/// trucks whose corridor ends there.
pub(crate) fn assign_parking(depots: &mut [Depot], vehicles: &[Vehicle]) {
    let hub_count = depots.len();
    for depot in depots.iter_mut() {
        depot.parking.clear();
    }
    for vehicle in vehicles {
        depots[vehicle.depot as usize].parking.push(vehicle.id);
    }
    for vehicle in vehicles.iter().filter(|v| v.kind == VehicleType::Truck) {
        let end = corridor(vehicle.id, hub_count).next_back().unwrap();
        if end != vehicle.depot {
            depots[end as usize].parking.push(vehicle.id);
        }
    }
    for depot in depots.iter() {
        if !depot.yard.is_empty() && depot.parking.len() > depot.yard.len() {
            eprintln!(
                "WARNING: depot {} has {} vehicles for {} yard slots; some slots are shared",
                depot.id,
                depot.parking.len(),
                depot.yard.len()
            );
        }
    }
}

/// Nearest road point, preferring roads at or below `prefer` km/h, then any road below
/// `reject` km/h (or with no known limit); only falls back to the plain nearest road with a
/// warning when nothing qualifies within `max_distance`.
fn snap_local(
    router: &Router,
    point: Point,
    max_distance: f64,
    prefer: u8,
    reject: u8,
    label: &str,
) -> Result<(Snapped, f64)> {
    let roads = router.nearest_roads(point, 10)?;
    let within = || roads.iter().filter(|r| r.distance < max_distance);
    let chosen = within()
        .find(|r| r.limit_kmh.is_some_and(|limit| limit <= prefer))
        .or_else(|| within().find(|r| r.limit_kmh.is_none_or(|limit| limit < reject)));
    if let Some(road) = chosen {
        return Ok((road.snapped.clone(), road.distance));
    }
    let road = &roads[0];
    eprintln!(
        "WARNING: {label}: no road under {reject} km/h within {max_distance:.0} m; using {:?} ({:?} km/h, {:.0} m)",
        road.name, road.limit_kmh, road.distance
    );
    Ok((road.snapped.clone(), road.distance))
}

fn snap_depot(routers: &Routers, name: &str, site: &DepotSite) -> Result<Stop> {
    let (snapped, distance) = snap_local(&routers.car, site.entrance, 600.0, 60, 80, name)
        .with_context(|| format!("snap {name} entrance"))?;
    ensure!(
        distance < 600.0,
        "{name} entrance is {distance:.0} m away from a mapped road"
    );
    let (truck, distance) = snap_local(&routers.truck, site.entrance, 600.0, 60, 80, name)
        .with_context(|| format!("snap {name} entrance to truck graph"))?;
    ensure!(
        distance < 600.0,
        "{name} entrance is {distance:.0} m away from a mapped truck road"
    );
    Ok(Stop {
        name: name.to_owned(),
        snapped,
        truck: Some(truck),
    })
}

fn snap_rest_stop(routers: &Routers, name: &str, lon: f64, lat: f64) -> Result<Stop> {
    let point = Point { lon, lat };
    let (snapped, distance, _) = routers
        .car
        .nearest(point)
        .with_context(|| format!("snap {name}"))?;
    ensure!(
        distance < 600.0,
        "{name} is {distance:.0} m away from a mapped road"
    );
    let (truck, distance, _) = routers
        .truck
        .nearest(point)
        .with_context(|| format!("snap {name} to truck graph"))?;
    ensure!(
        distance < 600.0,
        "{name} is {distance:.0} m away from a mapped truck road"
    );
    Ok(Stop {
        name: name.to_owned(),
        snapped,
        truck: Some(truck),
    })
}

fn customer_pool(router: &Router, origin: &Stop, depot: StopId, seed: u64) -> Result<Vec<Stop>> {
    let pool = customer_candidates(router, origin, depot, seed, true)?;
    if pool.len() >= 25 {
        return Ok(pool);
    }
    eprintln!(
        "WARNING: only {} customers around {} avoid roads of 80 km/h or more; allowing them",
        pool.len(),
        origin.name
    );
    let pool = customer_candidates(router, origin, depot, seed, false)?;
    ensure!(
        pool.len() >= 25,
        "not enough nearby road stops around {}",
        origin.name
    );
    Ok(pool)
}

fn customer_candidates(
    router: &Router,
    origin: &Stop,
    depot: StopId,
    seed: u64,
    avoid_fast: bool,
) -> Result<Vec<Stop>> {
    let mut rng =
        ChaCha8Rng::seed_from_u64(seed ^ (u64::from(depot) + 1).wrapping_mul(0x517cc1b727220a95));
    let mut candidates: Vec<Snapped> = Vec::with_capacity(48);
    // Regional operations have fewer dense neighbourhoods, so their radius is smaller.
    let radius = if depot < 8 { 13_000.0 } else { 7_000.0 };
    for _ in 0..160 {
        let theta = rng.random_range(0.0..std::f64::consts::TAU);
        let distance = rng.random_range(0.03_f64..1.0).sqrt() * radius;
        let candidate = origin
            .snapped
            .point
            .offset(distance * theta.cos(), distance * theta.sin());
        // Kerbside deliveries do not happen on motorways or fast arterials.
        let roads = router.nearest_roads(candidate, if avoid_fast { 5 } else { 1 })?;
        let Some(road) = roads.into_iter().find(|road| {
            road.distance <= 220.0 && !(avoid_fast && road.limit_kmh.is_some_and(|l| l >= 80))
        }) else {
            continue;
        };
        let snapped = road.snapped;
        if candidates
            .iter()
            .any(|existing| existing.point.distance(snapped.point) < 100.0)
        {
            continue;
        }
        candidates.push(snapped);
        if candidates.len() == 48 {
            break;
        }
    }
    let reachable = router
        .reachable_roundtrip(&origin.snapped, &candidates)
        .with_context(|| format!("validate local routes around {}", origin.name))?;
    Ok(candidates
        .into_iter()
        .zip(reachable)
        .filter_map(|(snapped, reachable)| reachable.then_some(snapped))
        .take(36)
        .enumerate()
        .map(|(i, snapped)| Stop {
            name: format!("{} customer {:02}", origin.name, i + 1),
            snapped,
            truck: None,
        })
        .collect())
}

fn hub_count(count: u32) -> usize {
    if count >= 3000 {
        hubs().len()
    } else {
        legacy_hubs()
    }
}

fn fleet(count: u32, seed: u64, year: i32) -> (Vec<Vehicle>, Vec<Driver>) {
    const FIRST: &[&str] = &[
        "Alex", "Sam", "Taylor", "Jordan", "Morgan", "Casey", "Pat", "Jamie", "Sasha", "Riley",
        "Kim", "Avery", "Hayden", "Blake", "Drew",
    ];
    const LAST: &[&str] = &[
        "Nguyen", "Smith", "Williams", "Singh", "Brown", "Kelly", "Chen", "Wilson", "Martin",
        "Ahmed", "Walker", "Lee", "Jones", "Taylor", "Harris", "Ryan", "Thomas", "Das", "Tran",
        "Bell", "King",
    ];
    let hub_count = hub_count(count);
    let mut depots: Vec<usize> = (0..hub_count).collect();
    let mut order = ChaCha8Rng::seed_from_u64(seed ^ 0xb385_8cc3_1153_f7ba);
    depots.shuffle(&mut order);
    (0..count)
        .map(|id| {
            let mut rng =
                ChaCha8Rng::seed_from_u64(seed.wrapping_add(u64::from(id)) ^ 0x115_52fe_44b1_a3db);
            let kind = match id % 5 {
                2 => VehicleType::Ute,
                3 => VehicleType::Truck,
                _ => VehicleType::Van,
            };
            let depot = if kind == VehicleType::Truck {
                corridor(id, hub_count).next().unwrap()
            } else if hub_count > legacy_hubs() {
                let group = id as usize / 5;
                depots[(group * 4 + [0, 1, 2, 0, 3][id as usize % 5]) % depots.len()] as StopId
            } else {
                depots[(id as usize + id as usize / 5) % depots.len()] as StopId
            };
            let models: &[(&str, &str, f32, f32)] = match kind {
                VehicleType::Van => &[
                    ("Toyota", "HiAce", 70.0, 0.094),
                    ("Ford", "Transit", 72.0, 0.106),
                    ("Mercedes-Benz", "Sprinter", 93.0, 0.119),
                ],
                VehicleType::Truck => &[
                    ("Kenworth", "T610", 850.0, 0.38),
                    ("Volvo", "FH", 750.0, 0.34),
                    ("Scania", "R 560", 800.0, 0.35),
                ],
                VehicleType::Ute => &[
                    ("Toyota", "HiLux", 80.0, 0.087),
                    ("Ford", "Ranger", 80.0, 0.099),
                    ("Isuzu", "D-MAX", 76.0, 0.088),
                ],
            };
            let (make, model, tank_l, litres_per_km) = models[rng.random_range(0..models.len())];
            let driver = Driver {
                id,
                name: format!(
                    "{} {}",
                    FIRST[rng.random_range(0..FIRST.len())],
                    LAST[rng.random_range(0..LAST.len())]
                ),
                depot,
                aggressiveness: rng.random_range(0.86..1.21),
            };
            let vehicle = Vehicle {
                id,
                depot,
                driver: id,
                kind,
                rego: plate(&hubs()[depot as usize].state, id, hub_count > legacy_hubs()),
                vin: format!("6FLSIM{:011X}", id).replace('I', "1"),
                make: make.to_owned(),
                model: model.to_owned(),
                year: (year - rng.random_range(0..9)) as u16,
                fuel_type: "diesel".to_owned(),
                tank_l,
                litres_per_km,
            };
            (vehicle, driver)
        })
        .unzip()
}

fn plate(state: &str, id: u32, expanded: bool) -> String {
    let alpha = |n| b"ABCDEFGHJKLMNPRSTUVWXYZ"[(n as usize) % 23] as char;
    let (a, b, c, d) = (alpha(id / 1000), alpha(id / 100), alpha(id / 10), alpha(id));
    match state {
        "NSW" => format!("{a}{b}-{:02}-{c}{d}", id % 100),
        "VIC" => format!("{}{a}{b}-{}{c}{d}", 1 + (id / 10000) % 9, id % 10),
        "QLD" => format!("{:03}-{a}{b}{}", id % 1000, id % 10),
        "WA" => format!("1{a}{b}{c}-{:03}", id % 1000),
        "SA" => format!("S{:03}-{a}{b}{c}", id % 1000),
        "TAS" => format!("{a}{:02}-{c}{}", id % 100, if expanded { b } else { d }),
        "NT" if expanded => format!("C{a}{b}-{:03}", id % 1000),
        "NT" => format!("C{a}-{:02}-{c}{d}", id % 100),
        "ACT" => format!("Y{a}{b}-{:02}{d}", id % 100),
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn fleet_variety_and_stable_identifiers() {
        let (vehicles, drivers) = fleet(300, 42, 2025);
        assert_eq!(drivers.len(), vehicles.len());
        assert_eq!(
            vehicles
                .iter()
                .filter(|v| v.kind == VehicleType::Truck)
                .count(),
            60
        );
        assert_eq!(
            vehicles
                .iter()
                .map(|v| &v.rego)
                .collect::<HashSet<_>>()
                .len(),
            300
        );
        assert_eq!(
            vehicles
                .iter()
                .map(|v| &v.vin)
                .collect::<HashSet<_>>()
                .len(),
            300
        );
        assert!(vehicles.iter().all(|v| v.vin.len() == 17));
        assert!(fleet(0, 42, 2025).0.is_empty());
    }

    #[test]
    fn linehaul_routes_begin_and_end_at_depots() {
        for route in LINE_HAUL {
            assert!((route[0] as usize) < legacy_hubs());
            assert!((*route.last().unwrap() as usize) < legacy_hubs());
            assert!(
                route
                    .iter()
                    .all(|&stop| (stop as usize) < legacy_hubs() + REST_STOPS.len())
            );
        }
    }

    #[test]
    fn expanded_fleet_mix_and_corridors() {
        let (vehicles, drivers) = fleet(3000, 42, 2025);
        let hub_count = hub_count(3000);
        assert_eq!(drivers.len(), 3000);
        for (kind, count) in [
            (VehicleType::Van, 1800),
            (VehicleType::Truck, 600),
            (VehicleType::Ute, 600),
        ] {
            assert_eq!(vehicles.iter().filter(|v| v.kind == kind).count(), count);
        }
        assert_eq!(
            vehicles
                .iter()
                .map(|v| &v.rego)
                .collect::<HashSet<_>>()
                .len(),
            3000
        );
        assert_eq!(
            vehicles
                .iter()
                .map(|v| v.depot)
                .collect::<HashSet<_>>()
                .len(),
            hub_count
        );
        for v in vehicles.iter().filter(|v| v.kind == VehicleType::Truck) {
            let mut stops = corridor(v.id, hub_count);
            assert_eq!(stops.next(), Some(v.depot));
            assert!((stops.next_back().unwrap() as usize) < hub_count);
            assert!(stops.all(|id| (id as usize) < hub_count + REST_STOPS.len()));
        }
        assert_eq!(
            corridor(3, hub_count).collect::<Vec<_>>(),
            [0, hub_count as StopId, 13, 1]
        );
    }
}
