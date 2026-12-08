use crate::catalog::Catalog;
use crate::model::*;
use crate::routing::RoadNames;
use crate::trip_paths::{TripPath, TripTracker};
use anyhow::{Context, Result, ensure};
use arrow_array::{
    ArrayRef, BooleanArray, Float32Array, Float64Array, Int32Array, Int64Array, RecordBatch,
    StringArray, TimestampMicrosecondArray, UInt8Array,
    builder::{Int64Builder, ListBuilder},
};
use arrow_schema::{Field, Schema};
use chrono::NaiveDate;
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, Encoding, ZstdLevel};
use parquet::file::properties::WriterProperties;
use parquet::schema::types::ColumnPath;
use rayon::prelude::*;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const ROW_GROUP: usize = 128 * 1024;
const FILE_ROWS: usize = 4 * 1024 * 1024;
const TELEMETRY_BATCH: usize = 32 * 1024;

macro_rules! batch {
    ($($name:literal => $values:expr, $nullable:expr;)+) => {{
        let columns: Vec<(&str, ArrayRef, bool)> = vec![$(($name, Arc::new($values), $nullable)),+];
        let fields: Vec<_> = columns.iter().map(|(n, a, nullable)| Field::new(*n, a.data_type().clone(), *nullable)).collect();
        let arrays = columns.into_iter().map(|(_, a, _)| a).collect();
        RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays)
    }};
}

fn timestamps(seconds: impl Iterator<Item = i64>) -> TimestampMicrosecondArray {
    TimestampMicrosecondArray::from_iter_values(seconds.map(|ts| ts * 1_000_000))
        .with_timezone("UTC")
}

fn writer(path: &Path, batch: &RecordBatch) -> Result<ArrowWriter<File>> {
    let mut options = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::try_new(1)?))
        .set_max_row_group_size(ROW_GROUP);
    if batch.column_by_name("speed_kmh").is_some() {
        for name in [
            "lat",
            "lon",
            "speed_kmh",
            "heading_deg",
            "odometer_km",
            "fuel_pct",
            "coolant_temp_c",
        ] {
            let col = ColumnPath::from(name);
            options = options
                .set_column_dictionary_enabled(col.clone(), false)
                .set_column_encoding(col, Encoding::BYTE_STREAM_SPLIT);
        }
        let ts = ColumnPath::from("ts");
        options = options
            .set_column_dictionary_enabled(ts.clone(), false)
            .set_column_encoding(ts, Encoding::DELTA_BINARY_PACKED);
    }
    let file = File::create_new(path).with_context(|| format!("create {}", path.display()))?;
    Ok(ArrowWriter::try_new(
        file,
        batch.schema(),
        Some(options.build()),
    )?)
}

fn one(path: &Path, batch: &RecordBatch) -> Result<()> {
    let mut writer = writer(path, batch)?;
    writer.write(batch)?;
    writer.close()?;
    Ok(())
}

pub struct Output {
    root: PathBuf,
    trips: ArrowWriter<File>,
    trip_paths: ArrowWriter<File>,
    /// One trip-path tracker per simulated vehicle, in output order.
    trip_trackers: Vec<(u32, TripTracker)>,
    events: ArrowWriter<File>,
    maintenance: ArrowWriter<File>,
}

impl Output {
    /// Reference tables for the whole fleet, but trips, paths, events, maintenance and telemetry
    /// only for `simulated` vehicles (a backfill shard), whose outputs arrive in this order.
    pub fn new(root: PathBuf, catalog: &Catalog, simulated: &[u32]) -> Result<Self> {
        let vehicles = catalog.vehicles.iter();
        one(
            &root.join("vehicles.parquet"),
            &batch! {
                "vehicle_id" => Int32Array::from_iter_values(vehicles.clone().map(|v| v.id as i32)), false;
                "depot_id" => Int32Array::from_iter_values(vehicles.clone().map(|v| v.depot as i32)), false;
                "driver_id" => Int32Array::from_iter_values(vehicles.clone().map(|v| v.driver as i32)), false;
                "vehicle_type" => StringArray::from_iter_values(vehicles.clone().map(|v| v.kind.label())), false;
                "rego" => StringArray::from_iter_values(vehicles.clone().map(|v| v.rego.as_str())), false;
                "vin" => StringArray::from_iter_values(vehicles.clone().map(|v| v.vin.as_str())), false;
                "make" => StringArray::from_iter_values(vehicles.clone().map(|v| v.make.as_str())), false;
                "model" => StringArray::from_iter_values(vehicles.clone().map(|v| v.model.as_str())), false;
                "model_year" => Int32Array::from_iter_values(vehicles.clone().map(|v| i32::from(v.year))), false;
                "fuel_type" => StringArray::from_iter_values(vehicles.clone().map(|v| v.fuel_type.as_str())), false;
                "tank_l" => Float32Array::from_iter_values(vehicles.map(|v| v.tank_l)), false;
            }?,
        )?;
        let drivers = catalog.drivers.iter();
        one(
            &root.join("drivers.parquet"),
            &batch! {
                "driver_id" => Int32Array::from_iter_values(drivers.clone().map(|v| v.id as i32)), false;
                "depot_id" => Int32Array::from_iter_values(drivers.clone().map(|v| v.depot as i32)), false;
                "name" => StringArray::from_iter_values(drivers.clone().map(|v| v.name.as_str())), false;
                "aggressiveness" => Float32Array::from_iter_values(drivers.map(|v| v.aggressiveness)), false;
            }?,
        )?;
        let depots = catalog.depots.iter();
        one(
            &root.join("depots.parquet"),
            &batch! {
                "depot_id" => Int32Array::from_iter_values(depots.clone().map(|v| v.id as i32)), false;
                "name" => StringArray::from_iter_values(depots.clone().map(|v| catalog.stop(v.id).name.as_str())), false;
                "state" => StringArray::from_iter_values(depots.clone().map(|v| v.state.as_str())), false;
                "timezone" => StringArray::from_iter_values(depots.clone().map(|v| v.zone.name())), false;
                "lat" => Float64Array::from_iter_values(depots.clone().map(|v| catalog.depot_site(v.id).lat)), false;
                "lon" => Float64Array::from_iter_values(depots.map(|v| catalog.depot_site(v.id).lon)), false;
            }?,
        )?;
        let stops = catalog.stops.iter();
        one(
            &root.join("stops.parquet"),
            &batch! {
                "stop_id" => Int32Array::from_iter_values((0..catalog.stops.len()).map(|id| id as i32)), false;
                "name" => StringArray::from_iter_values(stops.clone().map(|v| v.name.as_str())), false;
                "lat" => Float64Array::from_iter_values(stops.clone().map(|v| v.snapped.point.lat)), false;
                "lon" => Float64Array::from_iter_values(stops.map(|v| v.snapped.point.lon)), false;
            }?,
        )?;
        Ok(Self {
            trips: writer(&root.join("trips.parquet"), &trips(&[])?)?,
            trip_paths: writer(&root.join("trip_paths.parquet"), &trip_paths(&[])?)?,
            trip_trackers: simulated
                .iter()
                .map(|&id| (id, TripTracker::default()))
                .collect(),
            events: writer(&root.join("events.parquet"), &events(&[])?)?,
            maintenance: writer(&root.join("maintenance.parquet"), &maintenance(&[])?)?,
            root,
        })
    }

    pub fn day(
        &mut self,
        date: NaiveDate,
        output: &[ActorOutput],
        names: &RoadNames,
    ) -> Result<usize> {
        let partition = self.root.join("telemetry").join(format!("date={date}"));
        fs::create_dir_all(&partition)?;
        let labels = names.labels();
        let mut pings = output
            .iter()
            .flat_map(|actor| actor.pings.iter().map(move |ping| (actor.vehicle, ping)));
        let mut written = 0;
        for file in 0.. {
            let mut chunk = Vec::with_capacity(TELEMETRY_BATCH);
            chunk.extend(pings.by_ref().take(TELEMETRY_BATCH));
            if chunk.is_empty() {
                break;
            }
            let batch = telemetry(&chunk, &labels)?;
            let mut writer = writer(&partition.join(format!("part-{file:05}.parquet")), &batch)?;
            writer.write(&batch)?;
            let mut in_file = chunk.len();
            while in_file < FILE_ROWS {
                chunk.clear();
                chunk.extend(pings.by_ref().take(TELEMETRY_BATCH));
                if chunk.is_empty() {
                    break;
                }
                writer.write(&telemetry(&chunk, &labels)?)?;
                in_file += chunk.len();
            }
            writer.close()?;
            written += in_file;
        }
        self.trips.write(&trips(output)?)?;
        ensure!(
            self.trip_trackers.len() == output.len()
                && self
                    .trip_trackers
                    .iter()
                    .zip(output)
                    .all(|((id, _), actor)| *id == actor.vehicle),
            "daily output does not match the simulated vehicles"
        );
        let paths: Vec<_> = self
            .trip_trackers
            .par_iter_mut()
            .zip_eq(output)
            .flat_map_iter(|((_, tracker), actor)| tracker.advance(actor))
            .collect();
        self.trip_paths.write(&trip_paths(&paths)?)?;
        self.events.write(&events(output)?)?;
        self.maintenance.write(&maintenance(output)?)?;
        Ok(written)
    }

    pub fn finish(self) -> Result<()> {
        self.trips.close()?;
        self.trip_paths.close()?;
        self.events.close()?;
        self.maintenance.close()?;
        Ok(())
    }
}

fn telemetry(rows: &[(u32, &Ping)], labels: &[Arc<str>]) -> Result<RecordBatch> {
    let pings = rows.iter().map(|(_, ping)| *ping);
    Ok(batch! {
        "vehicle_id" => Int32Array::from_iter_values(rows.iter().map(|(id, _)| *id as i32)), false;
        "ts" => timestamps(pings.clone().map(|p| p.ts)), false;
        "lat" => Float64Array::from_iter_values(pings.clone().map(|p| p.position.lat)), false;
        "lon" => Float64Array::from_iter_values(pings.clone().map(|p| p.position.lon)), false;
        "speed_kmh" => Float32Array::from_iter_values(pings.clone().map(|p| p.speed_kmh)), false;
        "speed_limit_kmh" => UInt8Array::from_iter(pings.clone().map(|p| p.speed_limit_kmh)), true;
        "heading_deg" => Float32Array::from_iter_values(pings.clone().map(|p| p.heading_deg)), false;
        "odometer_km" => Float64Array::from_iter_values(pings.clone().map(|p| p.odometer_km)), false;
        "fuel_pct" => Float32Array::from_iter_values(pings.clone().map(|p| p.fuel_pct)), false;
        "engine_rpm" => Int32Array::from_iter_values(pings.clone().map(|p| i32::from(p.engine_rpm))), false;
        "coolant_temp_c" => Float32Array::from_iter_values(pings.clone().map(|p| p.coolant_temp_c)), false;
        "ignition" => BooleanArray::from_iter(pings.clone().map(|p| Some(p.ignition))), false;
        "trip_id" => Int64Array::from_iter(pings.clone().map(|p| p.trip_id)), true;
        "road_name" => StringArray::from_iter_values(pings.clone().map(|p| labels[p.road as usize].as_ref())), false;
        "state" => StringArray::from_iter_values(pings.map(|p| p.state.label())), false;
    }?)
}

pub fn live_batches(data: &[ActorOutput], names: &RoadNames) -> Result<[RecordBatch; 2]> {
    let rows = data
        .iter()
        .flat_map(|actor| actor.pings.iter().map(move |p| (actor.vehicle, p)))
        .collect::<Vec<_>>();
    Ok([telemetry(&rows, &names.labels())?, events(data)?])
}

fn trips(data: &[ActorOutput]) -> Result<RecordBatch> {
    let rows: Vec<_> = data.iter().flat_map(|a| &a.trips).collect();
    let r = rows.iter();
    Ok(batch! {
        "trip_id" => Int64Array::from_iter_values(r.clone().map(|v| v.id)), false;
        "run_id" => Int64Array::from_iter_values(r.clone().map(|v| v.run_id)), false;
        "vehicle_id" => Int32Array::from_iter_values(r.clone().map(|v| v.vehicle as i32)), false;
        "driver_id" => Int32Array::from_iter_values(r.clone().map(|v| v.driver as i32)), false;
        "origin_stop_id" => Int32Array::from_iter_values(r.clone().map(|v| v.origin as i32)), false;
        "destination_stop_id" => Int32Array::from_iter_values(r.clone().map(|v| v.destination as i32)), false;
        "start_ts" => timestamps(r.clone().map(|v| v.start_ts)), false;
        "end_ts" => timestamps(r.clone().map(|v| v.end_ts)), false;
        "distance_km" => Float64Array::from_iter_values(r.clone().map(|v| v.distance_km)), false;
        "route_duration_s" => Float32Array::from_iter_values(r.clone().map(|v| v.route_duration_s)), false;
        "fuel_used_l" => Float32Array::from_iter_values(r.map(|v| v.fuel_used_l)), false;
    }?)
}

fn trip_paths(paths: &[TripPath]) -> Result<RecordBatch> {
    let mut times = ListBuilder::new(Int64Builder::new());
    for path in paths {
        times.values().append_slice(&path.point_ts_ms);
        times.append(true);
    }
    Ok(batch! {
        "trip_id" => Int64Array::from_iter_values(paths.iter().map(|p| p.trip_id)), false;
        "vehicle_id" => Int32Array::from_iter_values(paths.iter().map(|p| p.vehicle_id as i32)), false;
        "start_ts" => timestamps(paths.iter().map(|p| p.start_ts)), false;
        "end_ts" => timestamps(paths.iter().map(|p| p.end_ts)), false;
        "polyline" => StringArray::from_iter_values(paths.iter().map(|p| p.polyline.as_str())), false;
        "point_ts_ms" => times.finish(), false;
    }?)
}

fn events(data: &[ActorOutput]) -> Result<RecordBatch> {
    let rows: Vec<_> = data.iter().flat_map(|a| &a.events).collect();
    let r = rows.iter();
    Ok(batch! {
        "ts" => timestamps(r.clone().map(|v| v.ts)), false;
        "vehicle_id" => Int32Array::from_iter_values(r.clone().map(|v| v.vehicle as i32)), false;
        "trip_id" => Int64Array::from_iter(r.clone().map(|v| v.trip)), true;
        "event_type" => StringArray::from_iter_values(r.clone().map(|v| v.kind)), false;
        "lat" => Float64Array::from_iter_values(r.clone().map(|v| v.position.lat)), false;
        "lon" => Float64Array::from_iter_values(r.clone().map(|v| v.position.lon)), false;
        "value" => Float32Array::from_iter(r.clone().map(|v| v.value)), true;
        "detail" => StringArray::from_iter_values(r.clone().map(|v| v.detail.as_str())), false;
        "fuel_station_id" => StringArray::from_iter(r.clone().map(|v| v.fuel_station_id.as_deref())), true;
        "fuel_station_name" => StringArray::from_iter(r.clone().map(|v| v.fuel_station_name.as_deref())), true;
        "fuel_station_brand" => StringArray::from_iter(r.map(|v| v.fuel_station_brand.as_deref())), true;
    }?)
}

fn maintenance(data: &[ActorOutput]) -> Result<RecordBatch> {
    let rows: Vec<_> = data.iter().flat_map(|a| &a.maintenance).collect();
    let r = rows.iter();
    Ok(batch! {
        "ts" => timestamps(r.clone().map(|v| v.ts)), false;
        "vehicle_id" => Int32Array::from_iter_values(r.clone().map(|v| v.vehicle as i32)), false;
        "depot_id" => Int32Array::from_iter_values(r.clone().map(|v| v.depot as i32)), false;
        "odometer_km" => Float64Array::from_iter_values(r.clone().map(|v| v.odometer_km)), false;
        "maintenance_type" => StringArray::from_iter_values(r.clone().map(|v| v.kind)), false;
        "description" => StringArray::from_iter_values(r.clone().map(|v| v.description.as_str())), false;
        "downtime_s" => Int32Array::from_iter_values(r.map(|v| v.downtime_s)), false;
    }?)
}
