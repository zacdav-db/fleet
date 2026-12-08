//! Small catalogs and route stubs for unit tests (no OSRM).

use crate::catalog::{Catalog, Depot, Stop, YardSlot, assign_parking};
use crate::fuel::FuelCatalog;
use crate::model::{Driver, Point, Vehicle, VehicleType};
use crate::routing::{Route, RouteLookup, RouteMissing, Segment, Snapped};
use anyhow::Result;
use std::sync::Arc;

pub(crate) fn straight(a: Point, b: Point) -> Route {
    Route {
        duration: (a.distance(b) / 14.0) as f32,
        segments: vec![Segment {
            a,
            b,
            length: a.distance(b).max(1.0) as f32,
            bearing: a.bearing(b),
            profile_speed: 14.0,
            speed_limit_kmh: Some(60),
            end_speed: 0.0,
            signal: false,
            road: 0,
        }],
    }
}

/// Routes every leg in a straight line, except legs the closure rejects (as routing failures).
pub(crate) struct Lookup<F: Fn(Point, Point) -> bool + Sync>(pub F);

pub(crate) fn everywhere() -> Lookup<impl Fn(Point, Point) -> bool + Sync> {
    Lookup(|_, _| false)
}

impl<F: Fn(Point, Point) -> bool + Sync> RouteLookup for Lookup<F> {
    fn route(&self, origin: &Snapped, destination: &Snapped) -> Result<Arc<Route>> {
        if (self.0)(origin.point, destination.point) {
            return Err(anyhow::Error::new(RouteMissing {
                origin: origin.point,
                destination: destination.point,
            }));
        }
        Ok(Arc::new(straight(origin.point, destination.point)))
    }

    fn detour(
        &self,
        from: &Snapped,
        station: &Snapped,
        to: &Snapped,
    ) -> Result<Option<(Arc<Route>, Arc<Route>)>> {
        Ok(self
            .route(from, station)
            .ok()
            .zip(self.route(station, to).ok()))
    }
}

pub(crate) fn stop(name: &str, point: Point) -> Stop {
    Stop {
        name: name.to_owned(),
        snapped: Snapped { point },
        truck: Some(Snapped { point }),
    }
}

/// Depots 0 and 1 (~28 km apart, Sydney time) with three customers each (stops 2–7) and, when
/// `yards`, 24 bays in a row; each depot's site is 80 m north of its entrance. One vehicle per entry.
pub(crate) fn catalog(fleet: &[(u32, VehicleType)], yards: bool) -> Catalog {
    let entrances = [
        Point {
            lon: 151.0,
            lat: -33.0,
        },
        Point {
            lon: 151.3,
            lat: -33.0,
        },
    ];
    let mut stops: Vec<Stop> = entrances
        .iter()
        .enumerate()
        .map(|(i, &p)| stop(&format!("Depot{i}"), p))
        .collect();
    let mut depots = Vec::new();
    for (i, &entrance) in entrances.iter().enumerate() {
        let first = stops.len() as u32;
        for (k, (east, north)) in [(1500.0, 200.0), (2500.0, -900.0), (-1800.0, 1200.0)]
            .into_iter()
            .enumerate()
        {
            stops.push(stop(
                &format!("Depot{i} customer {k}"),
                entrance.offset(east, north),
            ));
        }
        depots.push(Depot {
            id: i as u32,
            state: "NSW".to_owned(),
            zone: chrono_tz::Australia::Sydney,
            customers: (first..first + 3).collect(),
            site: entrance.offset(0.0, 80.0),
            yard: if yards {
                (0..24)
                    .map(|n| {
                        let p = entrance.offset(-46.0 + 4.0 * f64::from(n), 35.0);
                        YardSlot {
                            lon: p.lon,
                            lat: p.lat,
                            heading: 0.0,
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            },
            parking: Vec::new(),
        });
    }
    let vehicles: Vec<Vehicle> = fleet
        .iter()
        .enumerate()
        .map(|(id, &(depot, kind))| Vehicle {
            id: id as u32,
            depot,
            driver: id as u32,
            kind,
            rego: format!("TEST{id}"),
            vin: format!("6FLS1M{id:011}"),
            make: "Toyota".to_owned(),
            model: "HiAce".to_owned(),
            year: 2024,
            fuel_type: "diesel".to_owned(),
            tank_l: 70.0,
            litres_per_km: 0.1,
        })
        .collect();
    let drivers = vehicles
        .iter()
        .map(|v| Driver {
            id: v.id,
            name: format!("Driver {}", v.id),
            depot: v.depot,
            aggressiveness: 1.0,
        })
        .collect();
    assign_parking(&mut depots, &vehicles);
    Catalog {
        depots,
        stops,
        vehicles,
        drivers,
        fuel: FuelCatalog::default(),
    }
}

/// Adds one diesel station at `point` as a stop and returns its stop ID.
pub(crate) fn add_station(catalog: &mut Catalog, point: Point) -> u32 {
    let id = catalog.stops.len() as u32;
    catalog.fuel = serde_json::from_value(serde_json::json!({
        "stations": [{
            "id": "n42", "position": point, "name": "Test Servo", "brand": "Testco",
            "diesel": true, "truck_access": true, "truck_facilities": false
        }],
        "first_stop": id,
    }))
    .unwrap();
    catalog.stops.push(stop("Test Servo", point));
    id
}
