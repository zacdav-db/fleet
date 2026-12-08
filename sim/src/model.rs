use serde::{Deserialize, Serialize};

pub type StopId = u32;
pub type RoadId = u32;
pub const TICK: i64 = 5;
pub const HEARTBEAT: i64 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub lon: f64,
    pub lat: f64,
}

impl Point {
    pub fn offset(self, east: f64, north: f64) -> Self {
        Self {
            lon: self.lon + east / (111_195.0 * self.lat.to_radians().cos()),
            lat: self.lat + north / 111_195.0,
        }
    }

    pub fn distance2(self, other: Self) -> f64 {
        let x = (other.lon - self.lon) * self.lat.to_radians().cos();
        x * x + (other.lat - self.lat).powi(2)
    }

    pub fn distance(self, other: Self) -> f64 {
        self.distance2(other).sqrt() * 111_195.0
    }

    pub fn bearing(self, other: Self) -> f32 {
        let east = (other.lon - self.lon) * self.lat.to_radians().cos();
        east.atan2(other.lat - self.lat)
            .to_degrees()
            .rem_euclid(360.0) as f32
    }

    pub fn interpolate(self, other: Self, fraction: f64) -> Self {
        Self {
            lon: self.lon + (other.lon - self.lon) * fraction,
            lat: self.lat + (other.lat - self.lat) * fraction,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VehicleType {
    Van,
    Truck,
    Ute,
}

impl VehicleType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Van => "van",
            Self::Truck => "truck",
            Self::Ute => "field_service",
        }
    }

    pub fn max_speed(self) -> f32 {
        match self {
            Self::Truck => 100.0 / 3.6,
            _ => 133.0 / 3.6,
        }
    }

    pub fn acceleration(self) -> f32 {
        match self {
            Self::Van => 2.05,
            Self::Truck => 1.05,
            Self::Ute => 2.25,
        }
    }

    pub fn service_interval(self) -> f64 {
        if self == Self::Truck {
            35_000.0
        } else {
            15_000.0
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionState {
    Driving,
    Idling,
    Parked,
}

impl MotionState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Driving => "driving",
            Self::Idling => "idling",
            Self::Parked => "parked",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Vehicle {
    pub id: u32,
    pub depot: StopId,
    pub driver: u32,
    pub kind: VehicleType,
    pub rego: String,
    pub vin: String,
    pub make: String,
    pub model: String,
    pub year: u16,
    pub fuel_type: String,
    pub tank_l: f32,
    pub litres_per_km: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Driver {
    pub id: u32,
    pub name: String,
    pub depot: StopId,
    pub aggressiveness: f32,
}

#[derive(Debug, PartialEq)]
pub struct Ping {
    pub ts: i64,
    pub position: Point,
    pub speed_kmh: f32,
    pub speed_limit_kmh: Option<u8>,
    pub heading_deg: f32,
    pub odometer_km: f64,
    pub fuel_pct: f32,
    pub engine_rpm: u16,
    pub coolant_temp_c: f32,
    pub ignition: bool,
    pub trip_id: Option<i64>,
    pub road: RoadId,
    pub state: MotionState,
}

pub struct Trip {
    pub id: i64,
    pub run_id: i64,
    pub vehicle: u32,
    pub driver: u32,
    pub origin: StopId,
    pub destination: StopId,
    pub start_ts: i64,
    pub end_ts: i64,
    pub distance_km: f64,
    pub route_duration_s: f32,
    pub fuel_used_l: f32,
}

pub struct Event {
    pub ts: i64,
    pub vehicle: u32,
    pub trip: Option<i64>,
    pub kind: &'static str,
    pub position: Point,
    pub value: Option<f32>,
    pub detail: String,
    pub fuel_station_id: Option<String>,
    pub fuel_station_name: Option<String>,
    pub fuel_station_brand: Option<String>,
}

pub struct Maintenance {
    pub ts: i64,
    pub vehicle: u32,
    pub depot: StopId,
    pub odometer_km: f64,
    pub kind: &'static str,
    pub description: String,
    pub downtime_s: i32,
}

#[derive(Default)]
pub struct ActorOutput {
    pub vehicle: u32,
    pub pings: Vec<Ping>,
    pub events: Vec<Event>,
    pub trips: Vec<Trip>,
    pub maintenance: Vec<Maintenance>,
}
