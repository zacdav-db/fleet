use crate::catalog::Catalog;
use crate::model::*;
use crate::routing::{Route, RouteLookup, detour_budget, is_missing};
use anyhow::{Context, Result, ensure};
use chrono::{
    DateTime, Datelike, Days, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc, Weekday,
};
use chrono_tz::Tz;
use parking_lot::Mutex;
use rand::{Rng, SeedableRng, seq::SliceRandom};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

/// Walking-pace speed for moving between a yard bay and the depot's road entrance (9 km/h).
const YARD_SPEED: f32 = 2.5;
/// A `low_fuel` event fires each time the tank drops below this fraction.
const LOW_FUEL: f32 = 0.15;
/// Kerbside parking offset to the left of the direction of travel (Australia drives on the left).
const KERB_OFFSET_M: f64 = 3.0;
/// Telemetry cadence while the engine is off but the tank is being filled.
const REFILL_PING: i64 = 30;
/// Time between stopping at the pump and fuel starting to flow.
const FILL_DELAY: i64 = 30;
const FULL_TANK: f32 = 0.995;

#[derive(Serialize, Deserialize)]
struct Visit {
    stop: StopId,
    dwell: i64,
}

#[derive(Serialize, Deserialize)]
struct Leg {
    to: StopId,
    started: i64,
    segment: usize,
    offset: f32,
    speed: f32,
    signal_wait: u8,
    start_odometer: f64,
    start_fuel: f32,
    exited: bool,
    entered: bool,
    overspeed_ticks: u8,
    #[serde(default)]
    previous_accel: f32,
}

/// A straight, slow move between a yard bay and the depot's road entrance (no OSRM route).
#[derive(Serialize, Deserialize)]
struct YardMove {
    from: Point,
    to: Point,
    length: f32,
    travelled: f32,
    /// Heading to adopt once parked (the bay orientation); `None` when leaving the yard.
    park_heading: Option<f32>,
}

impl YardMove {
    fn new(from: Point, to: Point, park_heading: Option<f32>) -> Option<Self> {
        let length = from.distance(to) as f32;
        (length >= 1.0).then_some(Self {
            from,
            to,
            length,
            travelled: 0.0,
            park_heading,
        })
    }

    /// Ticks needed to complete the move.
    fn duration(&self) -> i64 {
        ((self.length / (YARD_SPEED * TICK as f32)).ceil() as i64).max(1) * TICK
    }

    /// Advances one tick and returns the metres covered.
    fn step(&mut self) -> f32 {
        let covered = (self.length - self.travelled).min(YARD_SPEED * TICK as f32);
        self.travelled += covered;
        covered
    }

    fn done(&self) -> bool {
        self.travelled >= self.length
    }

    fn position(&self) -> Point {
        if self.done() {
            self.to
        } else {
            self.from
                .interpolate(self.to, f64::from(self.travelled / self.length))
        }
    }
}

/// A fill in progress: when the vehicle stopped and how much fuel it had.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Refill {
    started: i64,
    from: f32,
}

fn after_cooldown(last: &mut Option<i64>, ts: i64) -> bool {
    if last.is_some_and(|previous| ts - previous < 60) {
        return false;
    }
    *last = Some(ts);
    true
}

#[derive(Serialize, Deserialize)]
enum Phase {
    Parked {
        wake: i64,
    },
    PreTrip {
        ready: i64,
        /// Depot bulk-tank top-up during pre-trip checks.
        #[serde(default)]
        refill: Option<Refill>,
    },
    /// Driving out of the depot yard to the road entrance before the OSRM leg.
    YardExit {
        yard: YardMove,
        leg: Leg,
    },
    Moving(Leg),
    /// Driving from the depot entrance to the vehicle's bay, then `then` (the dwell).
    YardEntry {
        yard: YardMove,
        then: Box<Phase>,
    },
    Dwell {
        ready: i64,
        idle_until: i64,
        idle_alarm: Option<i64>,
        /// Fuel-station fill in progress.
        refill: Option<Refill>,
    },
}

#[derive(Serialize, Deserialize)]
pub struct Actor {
    id: u32,
    schedule_seed: u64,
    rng: ChaCha8Rng,
    phase: Phase,
    next_tick: i64,
    last_ping: i64,
    engine_on: bool,
    stop: StopId,
    position: Point,
    heading: f32,
    fuel: f32,
    odometer: f64,
    coolant: f32,
    service_due: f64,
    fault: Option<u8>,
    plan: Vec<Visit>,
    territory: Vec<StopId>,
    visit: usize,
    trip_seq: i64,
    shift_seq: i64,
    trip: Option<i64>,
    drive_seconds: i64,
    break_seconds: i64,
    #[serde(default)]
    last_harsh_accel: Option<i64>,
    #[serde(default)]
    last_harsh_brake: Option<i64>,
    /// Whether the current dip below `LOW_FUEL` has already raised an event.
    #[serde(default)]
    low_fuel: bool,
}

/// Per-tick telemetry outputs of a phase step.
struct Tick {
    speed: f32,
    speed_limit_kmh: Option<u8>,
    road: RoadId,
    ignition: bool,
    next: i64,
}

struct Env<'a> {
    vehicle: &'a Vehicle,
    driver: &'a Driver,
    catalog: &'a Catalog,
    router: &'a dyn RouteLookup,
    home_zone: Tz,
    local_hour: f32,
}

fn refuel_threshold(kind: VehicleType) -> f32 {
    if kind == VehicleType::Truck {
        0.50
    } else {
        0.25
    }
}

/// Minimum pre-trip time when topping up from the depot bulk tank.
fn bulk_fill_time(kind: VehicleType) -> i64 {
    if kind == VehicleType::Truck { 720 } else { 300 }
}

/// Logs each unroutable leg once per process rather than every retry.
fn warn_missing(vehicle: u32, from: &str, to: &str) {
    static SEEN: OnceLock<Mutex<HashSet<(String, String)>>> = OnceLock::new();
    if SEEN
        .get_or_init(Default::default)
        .lock()
        .insert((from.to_owned(), to.to_owned()))
    {
        eprintln!("WARNING: no route {from} -> {to} (vehicle {vehicle}); skipping that visit");
    }
}

fn kerbside(point: Point, heading: f32) -> Point {
    let left = f64::from(heading - 90.0).to_radians();
    point.offset(KERB_OFFSET_M * left.sin(), KERB_OFFSET_M * left.cos())
}

impl Actor {
    pub(crate) fn next_tick(&self) -> i64 {
        self.next_tick
    }

    pub fn new(seed: u64, vehicle: &Vehicle, catalog: &Catalog, start: i64) -> Self {
        let schedule_seed = seed.wrapping_add(u64::from(vehicle.id));
        let mut rng = ChaCha8Rng::seed_from_u64(schedule_seed);
        let depot = &catalog.depots[vehicle.depot as usize];
        let mut territory = depot.customers.clone();
        territory.shuffle(&mut rng);
        territory.truncate(if vehicle.kind == VehicleType::Van {
            28
        } else {
            18
        });
        let odometer = if vehicle.kind == VehicleType::Truck {
            rng.random_range(35_000.0..560_000.0)
        } else {
            rng.random_range(5_000.0..165_000.0)
        };
        let service_due = odometer + rng.random_range(180.0..vehicle.kind.service_interval());
        let heading = rng.random_range(0.0..360.0);
        let fuel = vehicle.tank_l * rng.random_range(0.53..1.0);
        let slot = catalog.yard_slot(vehicle.id, vehicle.depot);
        let snapped = catalog
            .stop(vehicle.depot)
            .for_vehicle(vehicle.kind)
            .expect("missing depot snap")
            .point;
        Self {
            id: vehicle.id,
            schedule_seed,
            phase: Phase::Parked {
                wake: next_shift(schedule_seed, vehicle.kind, depot.zone, start),
            },
            next_tick: start,
            last_ping: start,
            engine_on: false,
            stop: vehicle.depot,
            position: slot.map_or(snapped, |slot| slot.point()),
            heading: slot.map_or(heading, |slot| slot.heading),
            fuel,
            odometer,
            coolant: 20.0,
            service_due,
            fault: None,
            plan: Vec::new(),
            territory,
            visit: 0,
            trip_seq: 0,
            shift_seq: 0,
            trip: None,
            drive_seconds: 0,
            break_seconds: 0,
            last_harsh_accel: None,
            last_harsh_brake: None,
            low_fuel: false,
            rng,
        }
    }

    pub fn advance(
        &mut self,
        end_exclusive: i64,
        catalog: &Catalog,
        router: &dyn RouteLookup,
    ) -> Result<ActorOutput> {
        let vehicle = &catalog.vehicles[self.id as usize];
        let driver = &catalog.drivers[vehicle.driver as usize];
        let home_zone = catalog.depots[vehicle.depot as usize].zone;
        let climate_lat = catalog.stop(vehicle.depot).snapped.point.lat.abs() as f32;
        let mut out = ActorOutput {
            vehicle: self.id,
            ..Default::default()
        };
        let mut route: Option<Arc<Route>> = None;
        let mut time_bucket = i64::MIN;
        let mut local_hour = 0.0;
        let mut ambient = 20.0;
        while self.next_tick < end_exclusive {
            let ts = self.next_tick;
            if ts.div_euclid(900) != time_bucket {
                time_bucket = ts.div_euclid(900);
                let local = stamp(time_bucket * 900).with_timezone(&home_zone);
                local_hour = local.hour() as f32 + local.minute() as f32 / 60.0;
                let summer =
                    ((local.ordinal() as f32 - 30.0) * std::f32::consts::TAU / 365.25).cos();
                let daily = ((local_hour - 15.0) * std::f32::consts::TAU / 24.0).cos();
                ambient = 29.0 - ((climate_lat - 12.0) * 0.56) + summer * 5.0 + daily * 4.0;
            }
            let elapsed = ts - self.last_ping;
            let phase = std::mem::replace(&mut self.phase, Phase::Parked { wake: i64::MAX });
            let mut tick = Tick {
                speed: 0.0,
                speed_limit_kmh: None,
                road: 0,
                ignition: false,
                next: ts + TICK,
            };
            let cx = Env {
                vehicle,
                driver,
                catalog,
                router,
                home_zone,
                local_hour,
            };
            self.phase = self.step(phase, ts, &cx, &mut tick, &mut route, &mut out)?;
            let Tick {
                speed,
                speed_limit_kmh,
                road,
                ignition,
                next,
            } = tick;
            self.thermal_and_idle(vehicle, elapsed, ambient, speed, ignition);
            self.check_low_fuel(ts, vehicle, &mut out);
            let state = if speed > 0.12 {
                MotionState::Driving
            } else if ignition {
                MotionState::Idling
            } else {
                MotionState::Parked
            };
            let east = gaussianish(&mut self.rng);
            let north = gaussianish(&mut self.rng);
            let rpm = if !ignition {
                0.0
            } else if speed < 0.12 {
                725.0 + self.rng.random_range(-45.0..45.0)
            } else {
                let (ratio, cap) = if vehicle.kind == VehicleType::Truck {
                    (260.0, 2200.0)
                } else {
                    (440.0, 3800.0)
                };
                (850.0 + (speed.sqrt() * ratio) + self.rng.random_range(-95.0..95.0)).min(cap)
            } as u16;
            out.pings.push(Ping {
                ts,
                position: self.position.offset(east, north),
                speed_kmh: speed * 3.6,
                speed_limit_kmh,
                heading_deg: self.heading,
                odometer_km: self.odometer,
                fuel_pct: self.fuel / vehicle.tank_l * 100.0,
                engine_rpm: rpm,
                coolant_temp_c: self.coolant,
                ignition,
                trip_id: self.trip,
                road,
                state,
            });
            self.last_ping = ts;
            self.engine_on = ignition;
            self.next_tick = next;
        }
        Ok(out)
    }

    fn step(
        &mut self,
        phase: Phase,
        ts: i64,
        cx: &Env,
        tick: &mut Tick,
        route: &mut Option<Arc<Route>>,
        out: &mut ActorOutput,
    ) -> Result<Phase> {
        let vehicle = cx.vehicle;
        let catalog = cx.catalog;
        Ok(match phase {
            Phase::Parked { wake } if ts >= wake => {
                self.trip = None;
                if let Some(until) = self.service(vehicle, catalog, ts, out) {
                    let zone = self.zone_here(catalog, cx.home_zone);
                    let wake = next_shift(self.schedule_seed, vehicle.kind, zone, until);
                    tick.next = heartbeat(ts).min(wake);
                    Phase::Parked { wake }
                } else {
                    self.prepare_run(vehicle, catalog);
                    tick.ignition = true;
                    let mut ready = ts + self.pretrip(vehicle.kind);
                    let refill = if catalog.is_depot(self.stop)
                        && self.fuel < vehicle.tank_l * refuel_threshold(vehicle.kind)
                    {
                        ready = ready.max(ts + bulk_fill_time(vehicle.kind));
                        self.refuel_event(out, ts, "refuel_start", Some(self.fuel), catalog);
                        Some(Refill {
                            started: ts,
                            from: self.fuel,
                        })
                    } else {
                        None
                    };
                    Phase::PreTrip { ready, refill }
                }
            }
            Phase::Parked { wake } => {
                tick.next = heartbeat(ts).min(wake);
                Phase::Parked { wake }
            }
            Phase::PreTrip { ready, refill } if ts >= ready => {
                tick.ignition = true;
                if let Some(refill) = refill {
                    self.finish_refill(out, ts, refill, vehicle, catalog);
                }
                self.begin_leg(ts, cx, tick, out)?
            }
            Phase::PreTrip { ready, refill } => {
                tick.ignition = true;
                if let Some(refill) = refill {
                    self.fill(refill, ts, ready, vehicle);
                }
                Phase::PreTrip { ready, refill }
            }
            Phase::YardExit { mut yard, leg } => {
                tick.ignition = true;
                self.yard_tick(&mut yard, tick, vehicle);
                if yard.done() {
                    Phase::Moving(leg)
                } else {
                    Phase::YardExit { yard, leg }
                }
            }
            Phase::YardEntry { mut yard, then } => {
                tick.ignition = true;
                self.yard_tick(&mut yard, tick, vehicle);
                if yard.done() {
                    if let Some(heading) = yard.park_heading {
                        self.heading = heading;
                    }
                    *then
                } else {
                    Phase::YardEntry { yard, then }
                }
            }
            Phase::Dwell { ready, refill, .. } if ts >= ready => {
                if let Some(refill) = refill {
                    self.finish_refill(out, ts, refill, vehicle, catalog);
                }
                if self.visit < self.plan.len() {
                    tick.ignition = true;
                    self.begin_leg(ts, cx, tick, out)?
                } else {
                    self.trip = None;
                    let min_rest = if vehicle.kind == VehicleType::Truck {
                        36_000
                    } else {
                        28_800
                    };
                    let zone = catalog
                        .depots
                        .get(self.stop as usize)
                        .context("shift ends away from a depot")?
                        .zone;
                    let wake = next_shift(self.schedule_seed, vehicle.kind, zone, ts + min_rest);
                    tick.next = heartbeat(ts).min(wake);
                    Phase::Parked { wake }
                }
            }
            Phase::Dwell {
                ready,
                idle_until,
                mut idle_alarm,
                refill,
            } => {
                tick.ignition = ts < idle_until;
                if idle_alarm == Some(ts) {
                    self.event(out, ts, "excessive_idle", Some(300.0), "idling seconds");
                    idle_alarm = None;
                }
                if let Some(refill) = refill {
                    self.fill(refill, ts, ready, vehicle);
                }
                if !tick.ignition {
                    tick.next = if refill.is_some() {
                        (ts + REFILL_PING).min(ready)
                    } else {
                        heartbeat(ts).min(ready)
                    };
                }
                Phase::Dwell {
                    ready,
                    idle_until,
                    idle_alarm,
                    refill,
                }
            }
            Phase::Moving(leg) => self.drive(leg, ts, cx, tick, route, out)?,
        })
    }

    fn drive(
        &mut self,
        mut leg: Leg,
        ts: i64,
        cx: &Env,
        tick: &mut Tick,
        route: &mut Option<Arc<Route>>,
        out: &mut ActorOutput,
    ) -> Result<Phase> {
        let vehicle = cx.vehicle;
        let catalog = cx.catalog;
        tick.ignition = true;
        if route.is_none() {
            let from = catalog.stop(self.stop);
            let to = catalog.stop(leg.to);
            let a = from
                .for_vehicle(vehicle.kind)
                .context("missing origin snap")?;
            let b = to
                .for_vehicle(vehicle.kind)
                .context("missing destination snap")?;
            match cx.router.route(a, b) {
                Ok(found) => *route = Some(found),
                Err(error) if is_missing(&error) => {
                    warn_missing(self.id, &from.name, &to.name);
                    return Ok(self.park_in_place(ts, cx, tick));
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("vehicle {}: {} -> {}", self.id, from.name, to.name)
                    });
                }
            }
        }
        let shape = route.as_ref().unwrap();
        ensure!(
            leg.segment < shape.segments.len(),
            "snapshot route cursor out of bounds"
        );
        let (distance, accel, brake, sustained_accel) = advance_motion(
            &mut leg,
            shape,
            vehicle.kind,
            cx.driver.aggressiveness,
            cx.local_hour,
            &mut self.rng,
        );
        self.drive_seconds += TICK;
        self.odometer += f64::from(distance) / 1000.0;
        let consumption = distance * vehicle.litres_per_km / 1000.0 * (1.0 + accel.max(0.0) * 0.10);
        self.fuel = (self.fuel - consumption).max(0.0);
        let arrived = leg.segment == shape.segments.len();
        let segment = &shape.segments[leg.segment.min(shape.segments.len() - 1)];
        let fraction = if arrived {
            1.0
        } else {
            f64::from(leg.offset / segment.length)
        };
        self.position = segment.a.interpolate(segment.b, fraction);
        self.heading = segment.bearing;
        tick.road = segment.road;
        tick.speed = leg.speed;
        tick.speed_limit_kmh = segment.speed_limit_kmh;
        if sustained_accel
            > (if vehicle.kind == VehicleType::Truck {
                1.22
            } else {
                2.45
            })
            && after_cooldown(&mut self.last_harsh_accel, ts)
        {
            self.event(out, ts, "harsh_accel", Some(sustained_accel), "m/s²");
        }
        if brake > 3.35 && after_cooldown(&mut self.last_harsh_brake, ts) {
            self.event(out, ts, "harsh_brake", Some(brake), "m/s²");
        }
        let overspeed = tick
            .speed_limit_kmh
            .map(|limit| tick.speed * 3.6 - f32::from(limit));
        leg.overspeed_ticks = if overspeed.is_some_and(|kmh| kmh > 10.0) {
            leg.overspeed_ticks.saturating_add(1)
        } else {
            0
        };
        if leg.overspeed_ticks == 3 {
            self.event(
                out,
                ts,
                "speeding",
                overspeed,
                "km/h above OSM tagged or estimated default limit for 15 s",
            );
        }
        self.geofences(ts, &mut leg, vehicle.kind, catalog, out);
        Ok(if arrived {
            let duration = shape.duration;
            *route = None;
            self.arrive(ts, &leg, duration, vehicle, catalog, out)
        } else {
            Phase::Moving(leg)
        })
    }

    /// Starts the next planned leg (via the yard when leaving a depot bay). With no routable
    /// visit left, which only happens when live routing fails, parks in place.
    fn begin_leg(
        &mut self,
        ts: i64,
        cx: &Env,
        tick: &mut Tick,
        out: &mut ActorOutput,
    ) -> Result<Phase> {
        let Some(leg) = self.depart(ts, cx.vehicle, cx.catalog, cx.router, out)? else {
            return Ok(self.park_in_place(ts, cx, tick));
        };
        Ok(match self.yard_exit(cx.vehicle, cx.catalog) {
            Some(yard) => Phase::YardExit { yard, leg },
            None => Phase::Moving(leg),
        })
    }

    /// Parks wherever the vehicle is until its next rostered shift, which re-plans from here.
    fn park_in_place(&mut self, ts: i64, cx: &Env, tick: &mut Tick) -> Phase {
        self.trip = None;
        tick.ignition = false;
        tick.speed = 0.0;
        let zone = self.zone_here(cx.catalog, cx.home_zone);
        let wake = next_shift(self.schedule_seed, cx.vehicle.kind, zone, ts + 3600);
        tick.next = heartbeat(ts).min(wake);
        Phase::Parked { wake }
    }

    fn zone_here(&self, catalog: &Catalog, home: Tz) -> Tz {
        catalog
            .depots
            .get(self.stop as usize)
            .map_or(home, |depot| depot.zone)
    }

    fn yard_exit(&self, vehicle: &Vehicle, catalog: &Catalog) -> Option<YardMove> {
        if !catalog.is_depot(self.stop) {
            return None;
        }
        catalog.yard_slot(vehicle.id, self.stop)?;
        let entrance = catalog.stop(self.stop).for_vehicle(vehicle.kind)?.point;
        // A vehicle parked mid-route (after a routing failure) rejoins its route instead.
        if self.position.distance(entrance) > 1000.0 {
            return None;
        }
        YardMove::new(self.position, entrance, None)
    }

    fn yard_tick(&mut self, yard: &mut YardMove, tick: &mut Tick, vehicle: &Vehicle) {
        let covered = yard.step();
        self.position = yard.position();
        self.heading = yard.from.bearing(yard.to);
        self.odometer += f64::from(covered) / 1000.0;
        self.drive_seconds += TICK;
        self.fuel = (self.fuel - covered * vehicle.litres_per_km / 1000.0).max(0.0);
        if covered > 0.0 {
            tick.speed = YARD_SPEED;
        }
    }

    /// Raises the tank linearly from the fill start (after `FILL_DELAY`) to full at `ready`.
    fn fill(&mut self, refill: Refill, ts: i64, ready: i64, vehicle: &Vehicle) {
        let start = refill.started + FILL_DELAY;
        let span = (ready - start).max(TICK) as f32;
        let k = ((ts - start) as f32 / span).clamp(0.0, 1.0);
        let target = vehicle.tank_l * FULL_TANK;
        self.fuel = self.fuel.max(refill.from + (target - refill.from) * k);
    }

    fn finish_refill(
        &mut self,
        out: &mut ActorOutput,
        ts: i64,
        refill: Refill,
        vehicle: &Vehicle,
        catalog: &Catalog,
    ) {
        self.fuel = vehicle.tank_l * FULL_TANK;
        let added = (self.fuel - refill.from).max(0.0);
        self.refuel_event(out, ts, "refuel", Some(added), catalog);
        self.low_fuel = false;
    }

    /// `refuel_start` / `refuel` at the current stop: an OSM fuel station or a depot bulk tank.
    fn refuel_event(
        &self,
        out: &mut ActorOutput,
        ts: i64,
        kind: &'static str,
        value: Option<f32>,
        catalog: &Catalog,
    ) {
        let place = &catalog.stop(self.stop).name;
        if let Some(station) = catalog.fuel.station(self.stop) {
            self.event(out, ts, kind, value, place);
            let event = out.events.last_mut().unwrap();
            event.fuel_station_id = Some(station.id.clone());
            event.fuel_station_name = station.name.clone();
            event.fuel_station_brand = station.brand.clone();
        } else {
            self.event(out, ts, kind, value, &format!("{place} depot bulk diesel"));
            out.events.last_mut().unwrap().fuel_station_name = Some(format!("{place} depot"));
        }
    }

    fn check_low_fuel(&mut self, ts: i64, vehicle: &Vehicle, out: &mut ActorOutput) {
        let low = self.fuel < vehicle.tank_l * LOW_FUEL;
        if low && !self.low_fuel {
            self.low_fuel = true;
            let pct = self.fuel / vehicle.tank_l * 100.0;
            self.event(out, ts, "low_fuel", Some(pct), "% of tank remaining");
        } else if !low {
            self.low_fuel = false;
        }
    }

    fn pretrip(&mut self, kind: VehicleType) -> i64 {
        align(
            self.rng.random_range(if kind == VehicleType::Truck {
                375..690
            } else {
                75..240
            }),
            TICK,
        )
    }

    fn prepare_run(&mut self, vehicle: &Vehicle, catalog: &Catalog) {
        self.shift_seq += 1;
        self.drive_seconds = 0;
        self.break_seconds = 0;
        self.visit = 0;
        self.plan.clear();
        if vehicle.kind == VehicleType::Truck {
            let stops = catalog.line_haul(self.id, vehicle.depot, self.stop);
            for (i, &stop) in stops.iter().enumerate() {
                let dwell = if i + 1 == stops.len() {
                    self.rng.random_range(15..36)
                } else {
                    self.rng.random_range(15..24)
                };
                self.plan.push(Visit {
                    stop,
                    dwell: dwell * 60,
                });
            }
            return;
        }
        let n = self.rng.random_range(if vehicle.kind == VehicleType::Van {
            10..=25
        } else {
            2..=5
        });
        let mut remaining = self.territory.clone();
        remaining.shuffle(&mut self.rng);
        remaining.truncate(n);
        let mut last = self.stop;
        while !remaining.is_empty() {
            let from = catalog.stop(last).snapped.point;
            let nearest = remaining
                .iter()
                .enumerate()
                .min_by(|&(_, &a), &(_, &b)| {
                    from.distance2(catalog.stop(a).snapped.point)
                        .total_cmp(&from.distance2(catalog.stop(b).snapped.point))
                })
                .unwrap()
                .0;
            let stop = remaining.swap_remove(nearest);
            let dwell = if vehicle.kind == VehicleType::Van {
                self.rng.random_range(5..16)
            } else {
                self.rng.random_range(35..100)
            };
            self.plan.push(Visit {
                stop,
                dwell: dwell * 60,
            });
            last = stop;
        }
        self.plan.push(Visit {
            stop: vehicle.depot,
            dwell: 600,
        });
    }

    /// Plans the leg to the next routable visit, inserting a fuel stop when low. Visits the
    /// live routing cannot reach are skipped; `None` means none (not even home) remain.
    fn depart(
        &mut self,
        ts: i64,
        vehicle: &Vehicle,
        catalog: &Catalog,
        router: &dyn RouteLookup,
        out: &mut ActorOutput,
    ) -> Result<Option<Leg>> {
        let origin = catalog.stop(self.stop);
        let from = origin
            .for_vehicle(vehicle.kind)
            .context("missing origin snap")?;
        let route = loop {
            let destination = catalog.stop(self.plan[self.visit].stop);
            let to = destination
                .for_vehicle(vehicle.kind)
                .context("missing destination snap")?;
            match router.route(from, to) {
                Ok(route) => break route,
                Err(error) if is_missing(&error) => {
                    warn_missing(self.id, &origin.name, &destination.name);
                    if self.visit + 1 >= self.plan.len() {
                        return Ok(None);
                    }
                    self.plan.remove(self.visit);
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "vehicle {}: {} -> {}",
                            self.id, origin.name, destination.name
                        )
                    });
                }
            }
        };
        if !catalog.fuel.stations.is_empty()
            && self.fuel < vehicle.tank_l * refuel_threshold(vehicle.kind)
            && catalog.fuel.station(self.plan[self.visit].stop).is_none()
        {
            let to = catalog
                .stop(self.plan[self.visit].stop)
                .for_vehicle(vehicle.kind)
                .context("missing destination snap")?;
            let reach = self.fuel / vehicle.litres_per_km * 850.0;
            let candidates =
                catalog
                    .fuel
                    .candidates(&route, vehicle.kind, vehicle.fuel_type == "diesel", reach);
            for id in candidates {
                let Some(station) = catalog.stop(id).for_vehicle(vehicle.kind) else {
                    continue;
                };
                if from.point.distance(station.point) < 10.0
                    || to.point.distance(station.point) < 10.0
                {
                    continue;
                }
                let Some((outward, onward)) = router.detour(from, station, to)? else {
                    continue;
                };
                let first = outward.distance();
                if first <= reach
                    && first + onward.distance() <= route.distance() + detour_budget(vehicle.kind)
                {
                    self.plan.insert(
                        self.visit,
                        Visit {
                            stop: id,
                            dwell: align(self.rng.random_range(260..450), TICK),
                        },
                    );
                    break;
                }
            }
        }
        self.trip_seq += 1;
        self.trip = Some((i64::from(self.id) << 40) | self.trip_seq);
        if self.fault.is_none() && self.rng.random_bool(0.0013) {
            let fault = self.rng.random_range(0..DTCS.len()) as u8;
            self.fault = Some(fault);
            self.event(out, ts, "fault", None, DTCS[fault as usize]);
        }
        Ok(Some(Leg {
            to: self.plan[self.visit].stop,
            started: ts,
            segment: 0,
            offset: 0.0,
            speed: 0.0,
            signal_wait: 0,
            start_odometer: self.odometer,
            start_fuel: self.fuel,
            exited: false,
            entered: false,
            overspeed_ticks: 0,
            previous_accel: 0.0,
        }))
    }

    fn geofences(
        &self,
        ts: i64,
        leg: &mut Leg,
        kind: VehicleType,
        catalog: &Catalog,
        out: &mut ActorOutput,
    ) {
        if !leg.exited && catalog.is_depot(self.stop) {
            let radius = catalog.geofence_radius(self.stop, kind);
            if self.position.distance(catalog.depot_site(self.stop)) > radius {
                self.event(
                    out,
                    ts,
                    "geofence_exit",
                    Some(radius as f32),
                    &catalog.stop(self.stop).name,
                );
                leg.exited = true;
            }
        }
        if !leg.entered && catalog.is_depot(leg.to) {
            let radius = catalog.geofence_radius(leg.to, kind);
            if self.position.distance(catalog.depot_site(leg.to)) <= radius {
                self.event(
                    out,
                    ts,
                    "geofence_enter",
                    Some(radius as f32),
                    &catalog.stop(leg.to).name,
                );
                leg.entered = true;
            }
        }
    }

    fn arrive(
        &mut self,
        ts: i64,
        leg: &Leg,
        nominal: f32,
        vehicle: &Vehicle,
        catalog: &Catalog,
        out: &mut ActorOutput,
    ) -> Phase {
        out.trips.push(Trip {
            id: self.trip.unwrap(),
            run_id: (i64::from(self.id) << 40) | self.shift_seq,
            vehicle: self.id,
            driver: vehicle.driver,
            origin: self.stop,
            destination: leg.to,
            start_ts: leg.started,
            end_ts: ts,
            distance_km: self.odometer - leg.start_odometer,
            route_duration_s: nominal,
            fuel_used_l: leg.start_fuel - self.fuel,
        });
        self.stop = leg.to;
        self.position = catalog
            .stop(leg.to)
            .for_vehicle(vehicle.kind)
            .unwrap()
            .point;
        let mut dwell = self.plan[self.visit].dwell;
        self.visit += 1;
        let mut idle = if self.rng.random_bool(0.33) {
            align(self.rng.random_range(50..175), TICK)
        } else {
            TICK
        };
        if self.rng.random_bool(0.032) {
            idle = align(self.rng.random_range(315..465), TICK).min(dwell);
        }
        if vehicle.kind == VehicleType::Truck {
            // Count rest with the engine off; service-area breaks are always off-duty.
            idle = TICK;
            let minimum_total = if self.drive_seconds >= 36_000 {
                3600
            } else if self.drive_seconds >= 27_000 {
                1800
            } else {
                900
            };
            dwell = dwell
                .max(900 + idle)
                .max(minimum_total - self.break_seconds + idle);
            self.break_seconds += dwell - idle;
        }
        let yard = if catalog.is_depot(leg.to) {
            catalog
                .yard_slot(vehicle.id, leg.to)
                .and_then(|slot| YardMove::new(self.position, slot.point(), Some(slot.heading)))
        } else {
            self.position = kerbside(self.position, self.heading);
            None
        };
        // Dwell timers start once the vehicle is in its bay.
        let delay = yard.as_ref().map_or(0, YardMove::duration);
        let refill = if catalog.fuel.station(leg.to).is_some() {
            self.refuel_event(out, ts, "refuel_start", Some(self.fuel), catalog);
            Some(Refill {
                started: ts,
                from: self.fuel,
            })
        } else {
            None
        };
        let dwell = Phase::Dwell {
            ready: ts + delay + dwell,
            idle_until: ts + delay + idle,
            idle_alarm: (idle > 300).then_some(ts + delay + 300),
            refill,
        };
        match yard {
            Some(yard) => Phase::YardEntry {
                yard,
                then: Box::new(dwell),
            },
            None => dwell,
        }
    }

    fn thermal_and_idle(
        &mut self,
        vehicle: &Vehicle,
        elapsed: i64,
        ambient: f32,
        speed: f32,
        ignition: bool,
    ) {
        if self.engine_on {
            let idle_rate = if vehicle.kind == VehicleType::Truck {
                2.1
            } else {
                0.75
            };
            if speed < 0.12 {
                self.fuel = (self.fuel - elapsed.min(TICK) as f32 * idle_rate / 3600.0).max(0.0);
            }
        }
        // Step to thermal equilibrium using a bounded first-order decay, even across quiet skips.
        let (target, time_constant) = if self.engine_on {
            (if speed < 0.12 { 87.0 } else { 94.0 }, 820.0)
        } else {
            (ambient, 2900.0)
        };
        self.coolant +=
            (target - self.coolant) * (elapsed as f32 / (time_constant + elapsed as f32));
        if ignition && self.coolant > 70.0 {
            self.coolant += self.rng.random_range(-0.06..0.06);
        }
    }

    fn service(
        &mut self,
        vehicle: &Vehicle,
        catalog: &Catalog,
        ts: i64,
        out: &mut ActorOutput,
    ) -> Option<i64> {
        let scheduled = self.odometer >= self.service_due;
        let (kind, description, downtime_s) = if let Some(fault) = self.fault.take() {
            (
                "repair",
                format!("Diagnose/repair {}", DTCS[fault as usize]),
                self.rng.random_range(3..9) * 3600,
            )
        } else if scheduled {
            self.service_due = self.odometer + vehicle.kind.service_interval();
            (
                "scheduled_service",
                "Oil and filter change, brake and tyre inspection".to_owned(),
                self.rng.random_range(2..5) * 3600,
            )
        } else {
            return None;
        };
        out.maintenance.push(Maintenance {
            ts,
            vehicle: self.id,
            depot: if catalog.is_depot(self.stop) {
                self.stop
            } else {
                vehicle.depot
            },
            odometer_km: self.odometer,
            kind,
            description,
            downtime_s,
        });
        Some(ts + i64::from(downtime_s))
    }

    fn event(
        &self,
        out: &mut ActorOutput,
        ts: i64,
        kind: &'static str,
        value: Option<f32>,
        detail: &str,
    ) {
        out.events.push(Event {
            ts,
            vehicle: self.id,
            trip: self.trip,
            kind,
            position: self.position,
            value,
            detail: detail.to_owned(),
            fuel_station_id: None,
            fuel_station_name: None,
            fuel_station_brand: None,
        });
    }
}

const DTCS: &[&str] = &[
    "P0401 EGR insufficient flow",
    "P0101 MAF range/performance",
    "P2002 DPF efficiency below threshold",
    "P2453 DPF pressure sensor range/performance",
];

fn advance_motion(
    leg: &mut Leg,
    route: &Route,
    kind: VehicleType,
    aggression: f32,
    local_hour: f32,
    rng: &mut ChaCha8Rng,
) -> (f32, f32, f32, f32) {
    let mut covered = 0.0;
    let mut accel: f32 = 0.0;
    let mut brake: f32 = 0.0;
    let mut sustained_accel: f32 = 0.0;
    let peak_am = (1.0 - (local_hour - 8.0).abs() / 1.65).max(0.0);
    let peak_pm = (1.0 - (local_hour - 17.0).abs() / 1.9).max(0.0);
    let peak = peak_am.max(peak_pm);
    let noise = rng.random_range(0.93..1.055);
    let hazard = if rng.random_bool(0.00035) { 0.58 } else { 1.0 };
    for _ in 0..TICK {
        if leg.segment == route.segments.len() {
            break;
        }
        if leg.signal_wait != 0 {
            leg.signal_wait -= 1;
            leg.previous_accel = 0.0;
            continue;
        }
        let s = &route.segments[leg.segment];
        let remaining = s.length - leg.offset;
        let traffic = if s.profile_speed < 23.0 {
            1.0 - peak * 0.29
        } else {
            1.0 - peak * 0.04
        };
        let limit = s
            .speed_limit_kmh
            .map_or(s.profile_speed, |v| f32::from(v) / 3.6);
        let compliance = 0.88 + (aggression - 0.86) * 0.57 + (aggression - 1.12).max(0.0) * 0.85;
        let reference = (limit * compliance).min(s.profile_speed * 1.45) * traffic * noise * hazard;
        let before = leg.speed;
        let next_remaining = (remaining - 0.5 * before).max(0.0);
        let safe_at_end =
            ((s.end_speed * s.end_speed + 3.3 * next_remaining + 0.825 * 0.825).sqrt() - 0.825)
                .max(0.75);
        let target = reference.min(kind.max_speed()).min(safe_at_end);
        let max_accel = kind.acceleration() * aggression * if before > 20.0 { 0.58 } else { 1.0 };
        leg.speed += (target - before).clamp(-if hazard < 1.0 { 4.5 } else { 3.1 }, max_accel);
        let mut travel = (before + leg.speed) * 0.5;
        while travel > 0.0 && leg.segment < route.segments.len() {
            let seg = &route.segments[leg.segment];
            let remaining = seg.length - leg.offset;
            let spend = remaining.min(travel);
            covered += spend;
            travel -= spend;
            if spend < remaining {
                leg.offset += spend;
                break;
            }
            leg.offset = 0.0;
            leg.segment += 1;
            if seg.signal || leg.segment == route.segments.len() {
                leg.speed = 0.0;
                if seg.signal {
                    leg.signal_wait = rng.random_range(8..38);
                }
                break;
            }
        }
        let change = leg.speed - before;
        accel = accel.max(change);
        sustained_accel = sustained_accel.max(change.min(leg.previous_accel));
        leg.previous_accel = change;
        brake = brake.max(before - leg.speed);
    }
    (covered, accel, brake, sustained_accel)
}

fn gaussianish(rng: &mut ChaCha8Rng) -> f64 {
    f64::from(rng.random::<f32>() - rng.random::<f32>()) * 7.348_469
}

fn stamp(ts: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(ts, 0).expect("simulation timestamp is in range")
}

fn align(ts: i64, quantum: i64) -> i64 {
    ts + (-ts).rem_euclid(quantum)
}

fn heartbeat(ts: i64) -> i64 {
    align(ts + 1, HEARTBEAT)
}

/// Shift-start windows (minutes after local midnight) and the share of each vehicle type on
/// them: day, afternoon and night rosters keep part of the fleet moving around the clock.
fn rosters(kind: VehicleType) -> [(f64, u32); 3] {
    match kind {
        VehicleType::Van => [(0.50, 6 * 60 + 30), (0.30, 13 * 60), (0.20, 21 * 60)],
        VehicleType::Ute => [(0.60, 7 * 60 + 15), (0.25, 12 * 60), (0.15, 19 * 60)],
        VehicleType::Truck => [(0.45, 5 * 60), (0.30, 13 * 60), (0.25, 19 * 60)],
    }
}

/// The vehicle's fixed roster start (minutes after local midnight), from its schedule seed.
fn roster_start(seed: u64, kind: VehicleType) -> u32 {
    let draw: f64 = ChaCha8Rng::seed_from_u64(seed ^ 0x2545_f491_4f6c_dd1d).random();
    let mut cumulative = 0.0;
    let rosters = rosters(kind);
    for (share, minute) in rosters {
        cumulative += share;
        if draw < cumulative {
            return minute;
        }
    }
    rosters[rosters.len() - 1].1
}

/// UTC instant of a local wall-clock time; times skipped by a DST change move forward an hour.
fn local_instant(zone: Tz, clock: NaiveDateTime) -> i64 {
    zone.from_local_datetime(&clock)
        .earliest()
        .or_else(|| {
            zone.from_local_datetime(&(clock + chrono::Duration::hours(1)))
                .earliest()
        })
        .expect("local time exists within an hour of a DST change")
        .timestamp()
}

fn next_shift(seed: u64, kind: VehicleType, zone: Tz, start: i64) -> i64 {
    let base = roster_start(seed, kind);
    let mut date = stamp(start).with_timezone(&zone).date_naive();
    loop {
        let day_seed =
            seed ^ (i64::from(date.num_days_from_ce()) as u64).wrapping_mul(0xd351b7af0387be2d);
        let mut rng = ChaCha8Rng::seed_from_u64(day_seed);
        let weakened = matches!(date.weekday(), Weekday::Sat | Weekday::Sun) || holiday(date);
        let coverage = match kind {
            VehicleType::Van => 0.29,
            VehicleType::Truck => 0.34,
            VehicleType::Ute => 0.12,
        };
        let works = !rng.random_bool(0.027) && (!weakened || rng.random_bool(coverage));
        let minute = base + rng.random_range(0..105);
        let clock = date.and_hms_opt(minute / 60, minute % 60, 0).unwrap();
        let utc = local_instant(zone, clock);
        if works && utc >= start {
            return utc;
        }
        date = date.checked_add_days(Days::new(1)).unwrap();
    }
}

fn holiday(date: NaiveDate) -> bool {
    if matches!(
        (date.month(), date.day()),
        (1, 1) | (1, 26) | (4, 25) | (12, 25 | 26)
    ) {
        return true;
    }
    // Substitute weekday holidays when these fixed-date holidays fall on a weekend.
    for (month, day) in [(1, 1), (1, 26), (12, 25), (12, 26)] {
        let fixed = NaiveDate::from_ymd_opt(date.year(), month, day).unwrap();
        if matches!(fixed.weekday(), Weekday::Sat | Weekday::Sun) {
            let days = if fixed.weekday() == Weekday::Sat || month == 12 {
                2
            } else {
                1
            };
            if fixed.checked_add_days(Days::new(days)) == Some(date) {
                return true;
            }
        }
    }
    let y = date.year();
    let a = y % 19;
    let b = y / 100;
    let c = y % 100;
    let h = (19 * a + b - b / 4 - (b - (b + 8) / 25 + 1) / 3 + 15) % 30;
    let l = (32 + 2 * (b % 4) + 2 * (c / 4) - h - c % 4) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let t = h + l - 7 * m + 114;
    let easter = NaiveDate::from_ymd_opt(y, (t / 31) as u32, (t % 31 + 1) as u32).unwrap();
    date == easter - chrono::Duration::days(2) || date == easter + chrono::Duration::days(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::Segment;

    #[test]
    fn follows_route_and_stops_without_passing_endpoint() {
        let a = Point {
            lon: 151.0,
            lat: -33.0,
        };
        let b = a.offset(100.0, 0.0);
        let route = Route {
            duration: 10.0,
            segments: vec![Segment {
                a,
                b,
                length: 100.0,
                bearing: 90.0,
                profile_speed: 15.0,
                speed_limit_kmh: Some(50),
                end_speed: 0.0,
                signal: false,
                road: 0,
            }],
        };
        let mut leg = Leg {
            to: 0,
            started: 0,
            segment: 0,
            offset: 0.0,
            speed: 0.0,
            signal_wait: 0,
            start_odometer: 0.0,
            start_fuel: 0.0,
            exited: false,
            entered: false,
            overspeed_ticks: 0,
            previous_accel: 0.0,
        };
        let mut rng = ChaCha8Rng::seed_from_u64(77);
        let distance: f32 = (0..10)
            .map(|_| advance_motion(&mut leg, &route, VehicleType::Van, 1.0, 11.0, &mut rng).0)
            .sum();
        assert!((distance - 100.0).abs() < 0.001);
        assert_eq!(leg.speed, 0.0);
        assert_eq!(leg.segment, route.segments.len());
    }

    #[test]
    fn rejects_an_isolated_acceleration_peak_but_keeps_sustained_acceleration() {
        let a = Point {
            lon: 151.0,
            lat: -33.0,
        };
        let route = Route {
            duration: 100.0,
            segments: vec![Segment {
                a,
                b: a.offset(2000.0, 0.0),
                length: 2000.0,
                bearing: 90.0,
                profile_speed: 25.0,
                speed_limit_kmh: Some(100),
                end_speed: 0.0,
                signal: false,
                road: 0,
            }],
        };
        let mut leg = Leg {
            to: 0,
            started: 0,
            segment: 0,
            offset: 0.0,
            speed: 0.0,
            signal_wait: 4,
            start_odometer: 0.0,
            start_fuel: 0.0,
            exited: false,
            entered: false,
            overspeed_ticks: 0,
            previous_accel: 0.0,
        };
        let mut rng = ChaCha8Rng::seed_from_u64(77);
        let (_, peak, _, sustained) =
            advance_motion(&mut leg, &route, VehicleType::Van, 1.3, 11.0, &mut rng);
        assert!(peak > 2.45 && sustained == 0.0);
        let (_, _, _, sustained) =
            advance_motion(&mut leg, &route, VehicleType::Van, 1.3, 11.0, &mut rng);
        assert!(sustained > 2.45);
    }

    #[test]
    fn harsh_event_cooldowns_are_independent_and_reset_at_sixty_seconds() {
        let (mut accel, mut brake) = (None, None);
        assert!(after_cooldown(&mut accel, 100));
        assert!(after_cooldown(&mut brake, 105));
        assert!(!after_cooldown(&mut accel, 105));
        assert!(!after_cooldown(&mut accel, 159));
        assert!(after_cooldown(&mut accel, 160));
        assert!(!after_cooldown(&mut brake, 160));
        assert!(after_cooldown(&mut brake, 165));
    }

    #[test]
    fn shifts_use_local_time_and_recognise_holidays() {
        let start = NaiveDate::from_ymd_opt(2025, 1, 6)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp()
            - 8 * 3600;
        for zone in [chrono_tz::Australia::Perth, chrono_tz::Australia::Sydney] {
            let local = stamp(next_shift(562, VehicleType::Van, zone, start)).with_timezone(&zone);
            let minute = local.hour() * 60 + local.minute();
            let base = roster_start(562, VehicleType::Van);
            assert!((base..base + 105).contains(&minute));
            assert!(local.timestamp() >= start);
        }
        for (m, d) in [(1, 1), (4, 18), (4, 21), (4, 25), (12, 26)] {
            assert!(holiday(NaiveDate::from_ymd_opt(2025, m, d).unwrap()));
        }
        assert!(!holiday(NaiveDate::from_ymd_opt(2025, 2, 17).unwrap()));
    }

    use crate::test_support::{self, Lookup, everywhere};

    fn utc(text: &str) -> i64 {
        DateTime::parse_from_rfc3339(text).unwrap().timestamp()
    }

    fn events(out: &ActorOutput) -> Vec<&str> {
        out.events.iter().map(|e| e.kind).collect()
    }

    #[test]
    fn rosters_keep_vehicles_on_shift_at_every_local_hour() {
        for zone in [chrono_tz::Australia::Sydney, chrono_tz::Australia::Perth] {
            // Monday 2025-03-03 00:00 local through the following Sunday.
            let week = local_instant(
                zone,
                NaiveDate::from_ymd_opt(2025, 3, 3)
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap(),
            );
            let mut shifts = Vec::new();
            let mut starts = HashSet::new();
            for id in 0..300_u32 {
                let kind = match id % 5 {
                    2 => VehicleType::Ute,
                    3 => VehicleType::Truck,
                    _ => VehicleType::Van,
                };
                let (hours, rest) = match kind {
                    VehicleType::Van => (6, 8),
                    VehicleType::Ute => (5, 8),
                    VehicleType::Truck => (9, 10),
                };
                let seed = 42 + u64::from(id);
                starts.insert((kind as u8, roster_start(seed, kind)));
                let mut t = week - 2 * 86_400;
                loop {
                    let start = next_shift(seed, kind, zone, t);
                    if start >= week + 7 * 86_400 {
                        break;
                    }
                    shifts.push((start, start + hours * 3600));
                    t = start + (hours + rest) * 3600;
                }
            }
            assert_eq!(starts.len(), 9, "every roster is used by each vehicle type");
            for hour in 0..168 {
                let sample = week + hour * 3600 + 1800;
                let on = shifts
                    .iter()
                    .filter(|(a, b)| (*a..*b).contains(&sample))
                    .count();
                assert!(on > 0, "{zone}: nobody on shift in local hour {hour}");
            }
        }
    }

    #[test]
    fn shift_starts_survive_dst_changes() {
        let sydney = chrono_tz::Australia::Sydney;
        // 02:30 on 2025-10-05 does not exist in Sydney (clocks jump from 02:00 to 03:00).
        let gap = NaiveDate::from_ymd_opt(2025, 10, 5)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        assert_eq!(
            stamp(local_instant(sydney, gap))
                .with_timezone(&sydney)
                .hour(),
            3
        );
        let mut t = utc("2025-04-04T00:00:00Z");
        for _ in 0..30 {
            let next = next_shift(7, VehicleType::Truck, sydney, t);
            assert!(next >= t);
            t = next + 3600;
        }
    }

    #[test]
    fn low_fuel_fires_once_per_crossing() {
        let catalog = test_support::catalog(&[(0, VehicleType::Van)], false);
        let vehicle = &catalog.vehicles[0];
        let mut actor = Actor::new(42, vehicle, &catalog, 0);
        let mut out = ActorOutput::default();
        for (fuel, expect) in [(11.5, 0), (10.0, 1), (9.0, 1), (40.0, 1), (10.0, 2)] {
            actor.fuel = fuel;
            actor.check_low_fuel(0, vehicle, &mut out);
            assert_eq!(out.events.len(), expect, "fuel {fuel}");
        }
        assert!(out.events.iter().all(|e| e.kind == "low_fuel"));
        assert!((out.events[0].value.unwrap() - 10.0 / 70.0 * 100.0).abs() < 1e-3);
    }

    #[test]
    fn low_fuel_vehicle_detours_to_a_station_and_fills_gradually() {
        let mut catalog = test_support::catalog(&[(0, VehicleType::Van)], false);
        let (c0, c1) = (2, 3);
        let midpoint = catalog
            .stop(c0)
            .snapped
            .point
            .interpolate(catalog.stop(c1).snapped.point, 0.5);
        let station = test_support::add_station(&mut catalog, midpoint.offset(0.0, 300.0));
        let vehicle = &catalog.vehicles[0];
        let start = utc("2025-03-04T01:00:00Z");
        let mut actor = Actor::new(42, vehicle, &catalog, start);
        actor.stop = c0;
        actor.position = catalog.stop(c0).snapped.point;
        actor.fuel = vehicle.tank_l * 0.2;
        actor.plan = vec![
            Visit {
                stop: c1,
                dwell: 300,
            },
            Visit {
                stop: 0,
                dwell: 600,
            },
        ];
        actor.visit = 0;
        actor.phase = Phase::Dwell {
            ready: start,
            idle_until: start,
            idle_alarm: None,
            refill: None,
        };
        let out = actor
            .advance(start + 4 * 3600, &catalog, &everywhere())
            .unwrap();
        assert!(out.trips.iter().any(|t| t.destination == station));
        let kinds = events(&out);
        let begin = kinds.iter().position(|k| *k == "refuel_start").unwrap();
        let end = kinds.iter().position(|k| *k == "refuel").unwrap();
        assert!(begin < end);
        let (started, finished) = (&out.events[begin], &out.events[end]);
        assert_eq!(started.fuel_station_id.as_deref(), Some("n42"));
        assert_eq!(finished.fuel_station_brand.as_deref(), Some("Testco"));
        assert!((started.value.unwrap() - vehicle.tank_l * 0.2).abs() < 1.0);
        assert!(
            (finished.value.unwrap() - (vehicle.tank_l * FULL_TANK - started.value.unwrap())).abs()
                < 0.01
        );
        // Kerbside: parked 3 m to the left of the road point.
        let offset = started
            .position
            .distance(catalog.stop(station).snapped.point);
        assert!(
            (offset - KERB_OFFSET_M).abs() < 0.01,
            "kerb offset {offset}"
        );
        let filling: Vec<f32> = out
            .pings
            .iter()
            .filter(|p| (started.ts..=finished.ts).contains(&p.ts))
            .map(|p| p.fuel_pct)
            .collect();
        assert!(filling.windows(2).all(|w| w[1] >= w[0] - 1e-4));
        assert!(
            filling.len() >= 6,
            "ramp is visible ({} pings)",
            filling.len()
        );
        let mid = filling[filling.len() / 2];
        assert!(mid > 25.0 && mid < 99.0, "fills gradually, midway {mid}%");
    }

    #[test]
    fn empty_tank_is_topped_up_from_the_depot_bulk_tank_before_a_shift() {
        let catalog = test_support::catalog(&[(0, VehicleType::Van)], true);
        let vehicle = &catalog.vehicles[0];
        let start = utc("2025-03-03T13:00:00Z");
        let mut actor = Actor::new(42, vehicle, &catalog, start);
        actor.fuel = vehicle.tank_l * 0.1;
        let out = actor
            .advance(start + 3 * 86_400, &catalog, &everywhere())
            .unwrap();
        let kinds = events(&out);
        assert_eq!(kinds[..3], ["low_fuel", "refuel_start", "refuel"]);
        let refuel = &out.events[2];
        assert_eq!(refuel.detail, "Depot0 depot bulk diesel");
        assert_eq!(refuel.fuel_station_name.as_deref(), Some("Depot0 depot"));
        assert!(refuel.fuel_station_id.is_none());
        let first_drive = out
            .pings
            .iter()
            .find(|p| p.state == MotionState::Driving)
            .unwrap();
        assert!(first_drive.ts >= refuel.ts && first_drive.fuel_pct > 99.0);
    }

    #[test]
    fn vehicles_drive_out_of_and_back_into_their_yard_bays() {
        let catalog = test_support::catalog(&[(0, VehicleType::Van), (0, VehicleType::Van)], true);
        let vehicle = &catalog.vehicles[1];
        let slot = *catalog.yard_slot(1, 0).unwrap();
        assert_ne!(
            slot,
            *catalog.yard_slot(0, 0).unwrap(),
            "bays do not collide"
        );
        let start = utc("2025-03-03T13:00:00Z");
        let mut actor = Actor::new(42, vehicle, &catalog, start);
        assert_eq!(actor.position, slot.point());
        let out = actor
            .advance(start + 3 * 86_400, &catalog, &everywhere())
            .unwrap();
        assert!(!out.trips.is_empty());
        let driving: Vec<&Ping> = out
            .pings
            .iter()
            .filter(|p| p.state == MotionState::Driving)
            .collect();
        let yard_kmh = YARD_SPEED * 3.6;
        // Leaves at yard speed with no road limit, then takes the road.
        assert!((driving[0].speed_kmh - yard_kmh).abs() < 1e-3);
        assert!(driving[0].speed_limit_kmh.is_none());
        assert!(driving.iter().any(|p| p.speed_limit_kmh.is_some()));
        // Returns to the same bay at yard speed and parks facing the bay heading.
        assert!((driving.last().unwrap().speed_kmh - yard_kmh).abs() < 1e-3);
        assert!(matches!(actor.phase, Phase::Parked { .. }));
        assert_eq!(actor.position, slot.point());
        assert_eq!(actor.heading, slot.heading);
        let kinds = events(&out);
        assert!(kinds.contains(&"geofence_exit") && kinds.contains(&"geofence_enter"));
        assert!(
            out.trips
                .iter()
                .all(|t| t.destination != 0 || t.end_ts <= out.pings.last().unwrap().ts)
        );
    }

    #[test]
    fn live_cache_misses_skip_visits_instead_of_stopping() {
        let catalog = test_support::catalog(&[(0, VehicleType::Van)], true);
        let vehicle = &catalog.vehicles[0];
        let blocked = catalog.stop(3).snapped.point;
        let lookup = Lookup(move |a: Point, b: Point| a == blocked || b == blocked);
        let start = utc("2025-03-03T13:00:00Z");
        let mut actor = Actor::new(42, vehicle, &catalog, start);
        let out = actor
            .advance(start + 4 * 86_400, &catalog, &lookup)
            .unwrap();
        assert!(
            out.trips.len() >= 3,
            "keeps working: {} trips",
            out.trips.len()
        );
        assert!(
            out.trips
                .iter()
                .all(|t| t.origin != 3 && t.destination != 3)
        );
        assert!(out.trips.iter().any(|t| t.destination == 0), "returns home");
    }

    #[test]
    fn a_vehicle_with_no_routes_parks_until_its_next_shift() {
        let catalog = test_support::catalog(&[(0, VehicleType::Van)], true);
        let vehicle = &catalog.vehicles[0];
        let start = utc("2025-03-03T13:00:00Z");
        let mut actor = Actor::new(42, vehicle, &catalog, start);
        let out = actor
            .advance(start + 3 * 86_400, &catalog, &Lookup(|_, _| true))
            .unwrap();
        assert!(out.trips.is_empty());
        assert!(out.pings.iter().all(|p| p.state != MotionState::Driving));
        assert!(matches!(actor.phase, Phase::Parked { .. }));
        // Real routing errors (OSRM in backfill) are still fatal.
        struct Broken;
        impl RouteLookup for Broken {
            fn route(
                &self,
                _: &crate::routing::Snapped,
                _: &crate::routing::Snapped,
            ) -> Result<Arc<Route>> {
                anyhow::bail!("OSRM unavailable")
            }
            fn detour(
                &self,
                _: &crate::routing::Snapped,
                _: &crate::routing::Snapped,
                _: &crate::routing::Snapped,
            ) -> Result<Option<(Arc<Route>, Arc<Route>)>> {
                Ok(None)
            }
        }
        let mut actor = Actor::new(42, vehicle, &catalog, start);
        assert!(
            actor
                .advance(start + 3 * 86_400, &catalog, &Broken)
                .is_err()
        );
    }
}
