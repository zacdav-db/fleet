mod live;

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{Datelike, NaiveDate};
use clap::{Args, Parser, Subcommand};
use fleetsim::Snapshot;
use fleetsim::catalog::{Catalog, DepotSite};
use fleetsim::fuel::FuelStation;
use fleetsim::model::ActorOutput;
use fleetsim::output::Output;
use fleetsim::routing::{Router, Routers};
use fleetsim::speed_limits::SpeedLimits;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

#[derive(Parser)]
#[command(about = "Deterministic real-road Australian fleet simulator")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// Local OSRM servers (car and truck graphs) and the speed-limit index built from the same extract.
#[derive(Args)]
struct Osrm {
    #[arg(long, default_value = "http://127.0.0.1:5000")]
    osrm_url: String,
    #[arg(long, default_value = "http://127.0.0.1:5001")]
    truck_osrm_url: String,
    #[arg(long)]
    speed_limits: PathBuf,
    #[arg(long, default_value_t = default_workers(), value_parser = clap::value_parser!(u32).range(1..=64))]
    workers: u32,
}

impl Osrm {
    /// Sizes the global thread pool and connects to both graphs.
    fn routers(&self) -> Result<Routers> {
        rayon::ThreadPoolBuilder::new()
            .num_threads(self.workers as usize)
            .build_global()?;
        let limits = Arc::new(SpeedLimits::load(&self.speed_limits)?);
        let workers = self.workers as usize;
        let car = Router::with_speed_limits(self.osrm_url.clone(), 16_384, workers, limits.clone());
        let truck = Router::with_speed_limits(self.truck_osrm_url.clone(), 16_384, workers, limits);
        Ok(Routers::new(car, truck))
    }
}

#[derive(Subcommand)]
enum Command {
    /// Build the fleet (depots, customers, fuel stations, vehicles) and write the initial snapshot.
    Catalog {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 3000, value_parser = clap::value_parser!(u32).range(1..=10_000))]
        vehicles: u32,
        #[arg(long, default_value_t = 42)]
        seed: u64,
        /// First simulated UTC date.
        #[arg(long)]
        start: NaiveDate,
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..24))]
        start_hour: u32,
        /// OSM fuel stations from osm_fuel.py.
        #[arg(long)]
        fuel_stations: PathBuf,
        /// Depot sites and yard bays from osm_depots.py, one per hub.
        #[arg(long)]
        depot_sites: PathBuf,
        #[command(flatten)]
        osrm: Osrm,
    },
    /// Simulate one shard of the fleet (vehicles whose home depot % shards == shard) for `days`
    /// from the catalog's start, writing Parquet tables and the shard's snapshot to `out`.
    Backfill {
        /// Initial snapshot from `fleetsim catalog`.
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long)]
        shard: u32,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=10_000))]
        shards: u32,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=3660))]
        days: u32,
        /// New, empty output directory.
        #[arg(long)]
        out: PathBuf,
        #[command(flatten)]
        osrm: Osrm,
    },
    /// Combine shard snapshots, listed in shard order, into one snapshot for live mode.
    MergeSnapshots {
        #[arg(long)]
        shards: usize,
        #[arg(long)]
        out: PathBuf,
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
    },
    /// Run the fleet in real time from a snapshot, streaming Arrow ticks to stdout (see live.rs).
    #[command(long_flag = "live")]
    Live {
        /// Merged backfill snapshot; used only when no checkpoint exists yet.
        #[arg(long)]
        snapshot: PathBuf,
        /// Snapshot rewritten every simulated minute; resumed from on restart.
        #[arg(long)]
        checkpoint: PathBuf,
        /// Stop this many seconds after catching up to wall-clock time.
        #[arg(long)]
        duration: Option<u64>,
        #[command(flatten)]
        osrm: Osrm,
    },
}

fn default_workers() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(64) as u32)
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Catalog {
            out,
            vehicles,
            seed,
            start,
            start_hour,
            fuel_stations,
            depot_sites,
            osrm,
        } => {
            ensure!(
                (1900..=2200).contains(&start.year()),
                "--start year must be between 1900 and 2200"
            );
            let started = Instant::now();
            let routers = osrm.routers()?;
            let sites = DepotSite::load(&depot_sites)?;
            let mut catalog = Catalog::build(&routers, vehicles, seed, start.year(), &sites)?;
            catalog.add_fuel(FuelStation::load(&fuel_stations)?, &routers)?;
            let snapshot = Snapshot::new(seed, timestamp(start, start_hour), catalog);
            write_snapshot(&snapshot, &out)?;
            println!(
                "Catalog: {} vehicles, {} places ({} depots) in {:.2}s -> {}",
                snapshot.catalog.vehicles.len(),
                snapshot.catalog.stops.len(),
                snapshot.catalog.depots.len(),
                started.elapsed().as_secs_f64(),
                out.display()
            );
            Ok(())
        }
        Command::Backfill {
            catalog,
            shard,
            shards,
            days,
            out,
            osrm,
        } => backfill(&catalog, shard as usize, shards as usize, days, &out, &osrm),
        Command::MergeSnapshots {
            shards,
            out,
            inputs,
        } => {
            ensure!(
                inputs.len() == shards,
                "expected {shards} shard snapshots, got {}",
                inputs.len()
            );
            let parts = inputs
                .iter()
                .map(|path| read_snapshot(path))
                .collect::<Result<Vec<_>>>()?;
            let merged = Snapshot::merge(parts)?;
            write_snapshot(&merged, &out)?;
            println!(
                "Merged {shards} shards: {} actors at UTC epoch {} -> {}",
                merged.catalog.vehicles.len(),
                merged.next_ts,
                out.display()
            );
            Ok(())
        }
        Command::Live {
            snapshot,
            checkpoint,
            duration,
            osrm,
        } => live::run(&snapshot, &checkpoint, &osrm.routers()?, duration),
    }
}

fn read_snapshot(path: &Path) -> Result<Snapshot> {
    serde_json::from_reader(BufReader::new(File::open(path)?))
        .with_context(|| format!("read snapshot {}", path.display()))
}

fn write_snapshot(snapshot: &Snapshot, path: &Path) -> Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let mut file = BufWriter::new(File::create(&partial)?);
    serde_json::to_writer(&mut file, snapshot)?;
    file.flush()?;
    drop(file);
    fs::rename(&partial, path)?;
    Ok(())
}

fn backfill(
    catalog: &Path,
    shard: usize,
    shards: usize,
    days: u32,
    out: &Path,
    osrm: &Osrm,
) -> Result<()> {
    ensure!(shard < shards, "--shard must be below --shards");
    fs::create_dir_all(out).with_context(|| format!("create {}", out.display()))?;
    ensure!(
        fs::read_dir(out)?.next().is_none(),
        "output directory must be empty: {}",
        out.display()
    );
    let started = Instant::now();
    let routers = osrm.routers()?;
    let mut snapshot = read_snapshot(catalog)?;
    ensure!(
        snapshot.next_ts == snapshot.start_ts,
        "--catalog must be an initial snapshot from `fleetsim catalog`"
    );
    let start_ts = snapshot.start_ts;
    let start_time = chrono::DateTime::from_timestamp(start_ts, 0).context("start instant")?;
    let end_ts = start_ts + i64::from(days) * 86_400;
    let simulated = snapshot.shard_vehicles(shard, shards);
    let output = Output::new(out.to_path_buf(), &snapshot.catalog, &simulated)?;
    let rows = std::thread::scope(|scope| -> Result<usize> {
        let (send, receive) = sync_channel::<(NaiveDate, Vec<ActorOutput>)>(1);
        let names = &routers.car.names;
        let writer = scope.spawn(move || -> Result<usize> {
            let mut output = output;
            let mut count = 0;
            for (date, rows) in receive {
                let daily = output.day(date, &rows, names)?;
                eprintln!("{date}: {daily} telemetry rows");
                count += daily;
            }
            output.finish()?;
            Ok(count)
        });
        let simulation = (|| -> Result<()> {
            let mut day = start_time.date_naive();
            while snapshot.next_ts < end_ts {
                let next = day.succ_opt().unwrap();
                let rows = snapshot.advance_shard(
                    timestamp(next, 0).min(end_ts),
                    |kind| routers.for_vehicle(kind),
                    shard,
                    shards,
                )?;
                send.send((day, rows))
                    .map_err(|_| anyhow!("output writer stopped"))?;
                day = next;
            }
            Ok(())
        })();
        drop(send);
        let count = writer
            .join()
            .map_err(|_| anyhow!("output writer panicked"))??;
        simulation?;
        Ok(count)
    })?;
    write_snapshot(&snapshot, &out.join("snapshot.json"))?;
    let elapsed = started.elapsed().as_secs_f64();
    let (car_hits, car_misses) = routers.car.stats();
    let (truck_hits, truck_misses) = routers.truck.stats();
    let (hits, misses) = (car_hits + truck_hits, car_misses + truck_misses);
    let ending = chrono::DateTime::from_timestamp(end_ts, 0).context("end instant")?;
    println!(
        "Backfill: shard {shard}/{shards}, {} vehicles x {days} days, UTC [{}, {})",
        simulated.len(),
        start_time.format("%Y-%m-%dT%H:%MZ"),
        ending.format("%Y-%m-%dT%H:%MZ"),
    );
    println!(
        "Telemetry: {rows} rows in {elapsed:.3}s ({:.0} rows/sec)",
        rows as f64 / elapsed
    );
    println!(
        "OSRM: {misses} routes fetched, {hits} reused; {} transport retries",
        routers.car.transport_retries() + routers.truck.transport_retries()
    );
    Ok(())
}

fn timestamp(date: NaiveDate, hour: u32) -> i64 {
    date.and_hms_opt(hour, 0, 0).unwrap().and_utc().timestamp()
}
