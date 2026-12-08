use crate::model::{Point, StopId, VehicleType};
use crate::routing::{Route, Routers, Snapped};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs::File, io::BufReader, path::Path};

#[derive(Serialize, Deserialize)]
pub struct FuelStation {
    pub id: String,
    position: Point,
    pub name: Option<String>,
    pub brand: Option<String>,
    diesel: bool,
    truck_access: bool,
    truck_facilities: bool,
}

impl FuelStation {
    pub fn load(path: &Path) -> Result<Vec<Self>> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        serde_json::from_reader(BufReader::new(file))
            .with_context(|| format!("parse {}", path.display()))
    }

    pub fn label(&self) -> &str {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.brand
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("Unnamed fuel station")
    }

    pub fn stop_label(&self, road: &str) -> String {
        let road = road.trim();
        let label = self.label();
        if road.is_empty()
            || self
                .name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty())
        {
            return label.to_owned();
        }
        let prefix = if label == "Unnamed fuel station" {
            "Fuel station"
        } else {
            label
        };
        format!("{prefix} — {road}")
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct FuelCatalog {
    pub stations: Vec<FuelStation>,
    pub first_stop: StopId,
    #[serde(skip)]
    grid: std::sync::OnceLock<HashMap<(i32, i32), Vec<usize>>>,
}

type StationSnaps = (Snapped, Option<Snapped>, String);

impl FuelCatalog {
    pub fn snap(
        stations: Vec<FuelStation>,
        first_stop: StopId,
        routers: &Routers,
    ) -> Result<(Self, Vec<StationSnaps>)> {
        let snapped = stations
            .into_par_iter()
            .map(|station| {
                let (position, distance, road) = routers.car.nearest(station.position)?;
                if distance >= 300.0 {
                    return Ok(None);
                }
                let truck = if station.truck_access {
                    let (snap, distance, _) = routers.truck.nearest(station.position)?;
                    (distance < 300.0).then_some(snap)
                } else {
                    None
                };
                Ok(Some((station, (position, truck, road))))
            })
            .collect::<Vec<Result<_>>>()
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        let (stations, positions): (Vec<_>, Vec<_>) = snapped.into_iter().flatten().unzip();
        ensure!(
            !stations.is_empty(),
            "no fuel stations snapped within 300 m"
        );
        Ok((
            Self {
                stations,
                first_stop,
                ..Self::default()
            },
            positions,
        ))
    }

    pub fn station(&self, id: StopId) -> Option<&FuelStation> {
        self.stations.get(id.checked_sub(self.first_stop)? as usize)
    }

    /// Up to 16 stations near the first `reach_m` metres of `route` that suit the vehicle, best first
    /// (close to the route and early along it; trucks need truck access).
    pub fn candidates(
        &self,
        route: &Route,
        kind: VehicleType,
        diesel: bool,
        reach_m: f32,
    ) -> Vec<StopId> {
        let grid = self.grid.get_or_init(|| {
            let mut grid = HashMap::<_, Vec<_>>::new();
            for (index, station) in self.stations.iter().enumerate() {
                grid.entry(cell(station.position)).or_default().push(index);
            }
            grid
        });
        let radius = if kind == VehicleType::Truck {
            1800.0
        } else {
            2500.0
        };
        let mut results = HashMap::<usize, f64>::new();
        let mut travelled = 0.0;
        for seg in &route.segments {
            if travelled > f64::from(reach_m) {
                break;
            }
            let length = f64::from(seg.length);
            let steps = (length / 1200.0).ceil().max(1.0) as u32;
            for step in 0..steps {
                let fraction = f64::from(step) / f64::from(steps);
                let progress = travelled + length * fraction;
                if progress > f64::from(reach_m) {
                    break;
                }
                let p = seg.a.interpolate(seg.b, fraction);
                let (x, y) = cell(p);
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        for &index in grid.get(&(x + dx, y + dy)).into_iter().flatten() {
                            let station = &self.stations[index];
                            if (diesel && !station.diesel)
                                || (kind == VehicleType::Truck
                                    && (!station.truck_access
                                        || (!station.truck_facilities
                                            && (seg.profile_speed < 18.0
                                                || p.distance(station.position) > 800.0))))
                            {
                                continue;
                            }
                            let lateral = p.distance(station.position);
                            if lateral > radius {
                                continue;
                            }
                            let score = progress * 0.025
                                + lateral
                                + if kind == VehicleType::Truck && !station.truck_facilities {
                                    450.0
                                } else {
                                    0.0
                                };
                            results
                                .entry(index)
                                .and_modify(|v| *v = v.min(score))
                                .or_insert(score);
                        }
                    }
                }
            }
            travelled += length;
        }
        let mut results: Vec<_> = results.into_iter().collect();
        results.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        results
            .into_iter()
            .take(16)
            .map(|(index, _)| self.first_stop + index as StopId)
            .collect()
    }
}

fn cell(point: Point) -> (i32, i32) {
    (
        (point.lon * 25.0).floor() as i32,
        (point.lat * 25.0).floor() as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::Segment;

    #[test]
    fn finds_reachable_stations_near_a_route_for_each_vehicle_type() {
        let a = Point {
            lon: 150.0,
            lat: -33.0,
        };
        let route = Route {
            duration: 250.0,
            segments: vec![Segment {
                a,
                b: a.offset(5000.0, 0.0),
                length: 5000.0,
                bearing: 90.0,
                profile_speed: 20.0,
                speed_limit_kmh: Some(80),
                end_speed: 0.0,
                signal: false,
                road: 0,
            }],
        };
        let station = |position, diesel, truck_access| FuelStation {
            id: "n10".into(),
            position,
            name: None,
            brand: Some("Example".into()),
            diesel,
            truck_access,
            truck_facilities: false,
        };
        let fuel = FuelCatalog {
            first_stop: 100,
            stations: vec![
                station(a.offset(100.0, 0.0), true, false),
                station(a.offset(1200.0, 300.0), true, true),
                station(a.offset(0.0, 12_000.0), true, true),
                station(a.offset(0.0, 30.0), false, true),
            ],
            ..FuelCatalog::default()
        };
        assert_eq!(
            fuel.candidates(&route, VehicleType::Truck, true, 5000.0),
            vec![101]
        );
        assert_eq!(
            fuel.candidates(&route, VehicleType::Van, true, 5000.0),
            vec![100, 101]
        );
        assert!(
            fuel.candidates(&route, VehicleType::Truck, true, 0.0)
                .is_empty()
        );
        assert!(
            FuelCatalog::default()
                .candidates(&route, VehicleType::Van, true, 5000.0)
                .is_empty()
        );
        assert_eq!(fuel.station(100).unwrap().label(), "Example");
        assert!(FuelStation::load(Path::new("/dev/null/fuel.json")).is_err());
    }

    #[test]
    fn stop_label_prefers_name_then_brand_and_road() {
        let mut station = FuelStation {
            id: "n10".into(),
            position: Point {
                lon: 150.0,
                lat: -33.0,
            },
            name: Some(" Example Boambee ".into()),
            brand: Some("Example".into()),
            diesel: true,
            truck_access: false,
            truck_facilities: false,
        };
        assert_eq!(station.stop_label("Pacific Highway"), "Example Boambee");
        station.name = Some(" ".into());
        assert_eq!(
            station.stop_label("Pacific Highway"),
            "Example — Pacific Highway"
        );
        assert_eq!(station.stop_label(""), "Example");
        station.brand = None;
        assert_eq!(
            station.stop_label("Pacific Highway"),
            "Fuel station — Pacific Highway"
        );
        assert_eq!(station.stop_label(" "), "Unnamed fuel station");
    }
}
