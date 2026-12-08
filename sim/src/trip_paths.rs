use crate::model::{ActorOutput, Point};

pub(crate) struct TripPath {
    pub trip_id: i64,
    pub vehicle_id: u32,
    pub start_ts: i64,
    pub end_ts: i64,
    pub polyline: String,
    pub point_ts_ms: Vec<i64>,
}

#[derive(Default)]
pub(crate) struct TripTracker {
    trip_id: Option<i64>,
    completed: bool,
    points: Vec<(i64, Point)>,
}

impl TripTracker {
    pub fn advance(&mut self, output: &ActorOutput) -> Vec<TripPath> {
        let mut paths = Vec::with_capacity(output.trips.len());
        let mut completed = output.trips.iter().peekable();
        for ping in &output.pings {
            if self.trip_id != ping.trip_id {
                self.trip_id = ping.trip_id;
                self.completed = false;
                self.points.clear();
            }
            let Some(id) = ping.trip_id else { continue };
            if self.completed {
                continue;
            }
            self.points.push((ping.ts, ping.position));
            if completed
                .peek()
                .is_some_and(|trip| trip.id == id && trip.end_ts == ping.ts)
            {
                let trip = completed.next().unwrap();
                let (polyline, point_ts_ms) = simplify(&self.points);
                paths.push(TripPath {
                    trip_id: trip.id,
                    vehicle_id: trip.vehicle,
                    start_ts: trip.start_ts,
                    end_ts: trip.end_ts,
                    polyline,
                    point_ts_ms,
                });
                self.points.clear();
                self.completed = true;
            }
        }
        paths
    }
}

fn simplify(points: &[(i64, Point)]) -> (String, Vec<i64>) {
    if points.is_empty() {
        return (String::new(), Vec::new());
    }
    let origin = points[0].1;
    let lon_scale = 111_195.0 * points[points.len() / 2].1.lat.to_radians().cos();
    let xy = points
        .iter()
        .map(|(_, p)| {
            (
                (p.lon - origin.lon) * lon_scale,
                (p.lat - origin.lat) * 111_195.0,
            )
        })
        .collect::<Vec<_>>();
    let mut keep = vec![false; points.len()];
    let end = points.len() - 1;
    keep[0] = true;
    keep[end] = true;
    let mut stack = vec![(0, end)];
    while let Some((lo, hi)) = stack.pop() {
        if hi <= lo + 1 {
            continue;
        }
        let (x, y) = xy[lo];
        let (dx, dy) = (xy[hi].0 - x, xy[hi].1 - y);
        let norm = dx * dx + dy * dy;
        let (mut best, mut selected) = (100.0, None);
        for (i, &(a, b)) in xy.iter().enumerate().take(hi).skip(lo + 1) {
            let (u, v) = (a - x, b - y);
            let t = if norm > 0.0 {
                ((u * dx + v * dy) / norm).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let error = (u - t * dx).powi(2) + (v - t * dy).powi(2);
            if error > best {
                best = error;
                selected = Some(i);
            }
        }
        if let Some(i) = selected {
            keep[i] = true;
            stack.extend([(lo, i), (i, hi)]);
        }
    }
    let mut polyline = String::new();
    let mut times = Vec::new();
    let mut last = [0; 2];
    for (&(ts, p), _) in points.iter().zip(keep).filter(|(_, keep)| *keep) {
        times.push(ts * 1000);
        for (prior, coord) in last.iter_mut().zip([p.lat, p.lon]) {
            let current = (coord * 1_000_000.0).round() as i64;
            let delta = current - *prior;
            *prior = current;
            let mut encoded = ((delta << 1) ^ (delta >> 63)) as u64;
            while encoded >= 32 {
                polyline.push(((encoded & 31) as u8 + 95) as char);
                encoded >>= 5;
            }
            polyline.push((encoded as u8 + 63) as char);
        }
    }
    (polyline, times)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_endpoints_on_straight_line_and_retains_a_bend() {
        let a = Point {
            lat: -33.0,
            lon: 151.0,
        };
        let b = Point {
            lat: -33.0,
            lon: 151.001,
        };
        let c = Point {
            lat: -33.0,
            lon: 151.002,
        };
        assert_eq!(simplify(&[]), (String::new(), vec![]));
        assert_eq!(simplify(&[(0, a)]), ("~bd}}@_{h__H".into(), vec![0]));
        assert_eq!(
            simplify(&[(0, a), (5, b), (10, c)]),
            ("~bd}}@_{h__H?_|B".into(), vec![0, 10000])
        );
        assert_eq!(
            simplify(&[(0, a), (5, b.offset(0.0, 15.0)), (10, c)]).1,
            vec![0, 5000, 10000]
        );
    }
}
