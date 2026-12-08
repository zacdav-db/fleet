use anyhow::{Context, Result, ensure};
use arrow_ipc::writer::StreamWriter;
use fleetsim::Snapshot;
use fleetsim::model::{TICK, VehicleType};
use fleetsim::output::live_batches;
use fleetsim::routing::{Route, RouteLookup, RouteMissing, Routers, Snapped, is_missing};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn checkpoint(snapshot: &Snapshot, path: &Path) -> Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".partial");
    let mut file = BufWriter::new(File::create(&temporary)?);
    serde_json::to_writer(&mut file, snapshot)?;
    file.flush()?;
    file.get_ref().sync_all()?;
    fs::rename(temporary, path)?;
    Ok(())
}

/// Live mode never stops the fleet over one bad leg: any routing failure becomes a per-vehicle
/// miss, which the actor handles by skipping the visit or parking until its next shift.
struct Tolerant<'a>(&'a dyn RouteLookup);

static ROUTE_ERRORS: AtomicU64 = AtomicU64::new(0);

fn report(error: &anyhow::Error) {
    let count = ROUTE_ERRORS.fetch_add(1, Ordering::Relaxed);
    if !is_missing(error) && (count < 20 || count.is_power_of_two()) {
        eprintln!("WARNING: live routing error #{}: {error:#}", count + 1);
    }
}

impl RouteLookup for Tolerant<'_> {
    fn route(&self, origin: &Snapped, destination: &Snapped) -> Result<Arc<Route>> {
        self.0.route(origin, destination).map_err(|error| {
            report(&error);
            anyhow::Error::new(RouteMissing {
                origin: origin.point,
                destination: destination.point,
            })
        })
    }

    fn detour(
        &self,
        from: &Snapped,
        station: &Snapped,
        to: &Snapped,
    ) -> Result<Option<(Arc<Route>, Arc<Route>)>> {
        Ok(self.0.detour(from, station, to).unwrap_or_else(|error| {
            report(&error);
            None
        }))
    }
}

fn wall_time() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn run(initial: &Path, state: &Path, routers: &Routers, duration: Option<u64>) -> Result<()> {
    ensure!(
        initial != state,
        "checkpoint must be separate from backfill snapshot"
    );
    let startup = Instant::now();
    let (car, truck) = (Tolerant(&routers.car), Tolerant(&routers.truck));
    let names = &routers.car.names;
    let lookup = |kind: VehicleType| -> &dyn RouteLookup {
        if kind == VehicleType::Truck {
            &truck
        } else {
            &car
        }
    };
    let input = if state.try_exists()? { state } else { initial };
    let mut snapshot: Snapshot = serde_json::from_reader(BufReader::new(File::open(input)?))
        .with_context(|| format!("read snapshot {}", input.display()))?;
    let mut last_checkpoint = snapshot.next_ts;
    let mut output = BufWriter::new(io::stdout().lock());
    let mut ack = io::stdin().lock();
    let mut line = String::new();
    let mut bytes = Vec::new();
    let mut live_started = None;
    loop {
        let now = wall_time();
        let tick = now.div_euclid(TICK) * TICK;
        if snapshot.next_ts > tick {
            let delay = snapshot.next_ts - now;
            thread::sleep(Duration::from_secs(delay.min(TICK) as u64));
            continue;
        }
        let catching_up = live_started.is_none() && snapshot.next_ts < tick;
        if !catching_up && live_started.is_none() {
            eprintln!(
                "Catch-up complete in {:.3}s at UTC epoch {}",
                startup.elapsed().as_secs_f64(),
                snapshot.next_ts
            );
            live_started = Some(Instant::now());
        }
        let end = if catching_up {
            (snapshot.next_ts + 300).min(tick)
        } else {
            snapshot.next_ts + TICK
        };
        let data = snapshot.advance(end, lookup)?;
        output.write_all(&[u8::from(!catching_up)])?;
        output.write_all(&end.to_le_bytes())?;
        for batch in live_batches(&data, names)? {
            bytes.clear();
            let mut stream = StreamWriter::try_new(&mut bytes, &batch.schema())?;
            stream.write(&batch)?;
            stream.finish()?;
            let len = u32::try_from(bytes.len()).context("Arrow IPC batch too large")?;
            output.write_all(&len.to_le_bytes())?;
            output.write_all(&bytes)?;
        }
        output.flush()?;
        line.clear();
        ack.read_line(&mut line)?;
        ensure!(
            line.trim().parse::<i64>().ok() == Some(end),
            "sink did not acknowledge tick ending {end}"
        );
        let done = live_started
            .zip(duration)
            .is_some_and(|(start, seconds)| start.elapsed() >= Duration::from_secs(seconds));
        if end - last_checkpoint >= 60 || done {
            checkpoint(&snapshot, state)?;
            last_checkpoint = end;
        }
        if done {
            return Ok(());
        }
    }
}
