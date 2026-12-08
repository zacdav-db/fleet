use fleetsim::Snapshot;
use fleetsim::catalog::{Catalog, Depot, Stop};
use fleetsim::model::{Driver, MotionState, Point, Vehicle, VehicleType};
use fleetsim::routing::{Router, Routers, Snapped};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

fn fixture() -> Catalog {
    let stops = [151.0, 151.02]
        .into_iter()
        .map(|lon| Stop {
            name: lon.to_string(),
            truck: None,
            snapped: Snapped {
                point: Point { lon, lat: -33.0 },
            },
        })
        .collect();
    Catalog {
        depots: vec![Depot {
            id: 0,
            state: "NSW".to_owned(),
            zone: chrono_tz::Australia::Sydney,
            customers: vec![1],
            site: Point {
                lon: 151.0,
                lat: -33.0,
            },
            yard: Vec::new(),
            parking: vec![0],
        }],
        stops,
        fuel: Default::default(),
        vehicles: vec![Vehicle {
            id: 0,
            depot: 0,
            driver: 0,
            kind: VehicleType::Van,
            rego: "AA-01-AA".to_owned(),
            vin: "6FLS1M00000000001".to_owned(),
            make: "Toyota".to_owned(),
            model: "HiAce".to_owned(),
            year: 2024,
            fuel_type: "diesel".to_owned(),
            tank_l: 70.0,
            litres_per_km: 0.1,
        }],
        drivers: vec![Driver {
            id: 0,
            name: "Sam Bell".to_owned(),
            depot: 0,
            aggressiveness: 1.0,
        }],
    }
}

#[test]
fn resumes_during_a_route_with_the_same_pings_and_actor_state() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let (stop, shutdown) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                shutdown.recv_timeout(Duration::from_millis(2))
            {
                let Ok((mut connection, _)) = listener.accept() else {
                    continue;
                };
                let mut request = String::new();
                BufReader::new(&connection).read_line(&mut request).unwrap();
                let geometry = if request.contains("/151.000000,-33.000000;") {
                    "~bd}}@_{h__H?_af@"
                } else {
                    "~bd}}@_}o\u{60}_H?~\u{60}f@"
                };
                let response = json!({
                    "code": "Ok",
                    "routes": [{
                        "geometry": geometry,
                        "duration": 155.0,
                        "legs": [{
                            "annotation": {"distance":[1865.0], "duration":[155.0], "speed":[12.0], "nodes":[10, 20]},
                            "steps": [
                                {"name":"Example Road", "geometry":geometry, "maneuver":{"type":"depart"}},
                                {"name":"Example Road", "geometry":"AA", "maneuver":{"type":"arrive"}}
                            ]
                        }]
                    }]
                })
                .to_string();
                write!(
                    connection,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
        });
        let start = chrono::DateTime::parse_from_rfc3339("2025-01-05T18:00:00Z")
            .unwrap()
            .timestamp();
        let end = start + 86_400;
        let router = Routers::new(
            Router::new(root.clone(), 16, 1),
            Router::new(root.clone(), 16, 1),
        );
        let initial = Snapshot::new(42, start, fixture());
        let initial_json = serde_json::to_vec(&initial).unwrap();
        let mut direct = initial;
        let all = direct
            .advance(end, |kind| router.for_vehicle(kind))
            .unwrap()
            .remove(0);
        let split = all
            .pings
            .iter()
            .find(|p| p.state == MotionState::Driving)
            .unwrap()
            .ts
            + 15;
        let mut subdivided: Snapshot = serde_json::from_slice(&initial_json).unwrap();
        assert!(
            subdivided
                .advance(start - 5, |kind| router.for_vehicle(kind))
                .is_err()
        );
        assert!(
            subdivided
                .advance(start + 3, |kind| router.for_vehicle(kind))
                .is_err()
        );
        assert!(
            subdivided
                .advance(start, |kind| router.for_vehicle(kind))
                .unwrap()[0]
                .pings
                .is_empty()
        );
        let mut first = subdivided
            .advance(split, |kind| router.for_vehicle(kind))
            .unwrap()
            .remove(0)
            .pings;
        let json = serde_json::to_vec(&subdivided).unwrap();
        let mut resumed: Snapshot = serde_json::from_slice(&json).unwrap();
        let cold_router = Routers::new(Router::new(root.clone(), 16, 1), Router::new(root, 16, 1));
        let second = resumed
            .advance(end, |kind| cold_router.for_vehicle(kind))
            .unwrap()
            .remove(0);
        assert!(second.pings[0].state == MotionState::Driving);
        first.extend(second.pings);
        assert_eq!(first, all.pings);
        assert_eq!(
            serde_json::to_vec(&resumed).unwrap(),
            serde_json::to_vec(&direct).unwrap()
        );
        drop(stop);
    });
}
