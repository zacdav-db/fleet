use anyhow::{Context, Result, ensure};
use std::path::Path;

const MAGIC: &[u8] = b"AUSPD002";
const RECORD: usize = 19;

#[derive(Default)]
pub struct SpeedLimits {
    records: Vec<u8>,
}

impl SpeedLimits {
    pub fn load(path: &Path) -> Result<Self> {
        let file = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let records = file
            .strip_prefix(MAGIC)
            .context("invalid speed-limit header")?;
        ensure!(
            !records.is_empty() && records.len().is_multiple_of(RECORD),
            "invalid speed-limit record count"
        );
        Ok(Self { records: file })
    }

    pub(crate) fn get(&self, from: u64, to: u64) -> Option<u8> {
        let (a, b, direction) = if from < to {
            (from, to, 17)
        } else {
            (to, from, 18)
        };
        let records = self.records.get(MAGIC.len()..)?;
        let key = |row: &[u8]| {
            (
                u64::from_le_bytes(row[..8].try_into().unwrap()),
                u64::from_le_bytes(row[8..16].try_into().unwrap()),
            )
        };
        let mut low = 0;
        let mut high = records.len() / RECORD;
        while low < high {
            let mid = low + (high - low) / 2;
            let row = &records[mid * RECORD..][..RECORD];
            if key(row) < (a, b) {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        let mut fallback = None;
        for row in records[low * RECORD..].as_chunks::<RECORD>().0 {
            if key(row) != (a, b) {
                break;
            }
            let speed = row[direction];
            if !(5..=150).contains(&speed) {
                continue;
            }
            if row[16] & (if direction == 17 { 2 } else { 1 }) == 0 {
                return Some(speed);
            }
            fallback = Some(fallback.map_or(speed, |previous: u8| previous.min(speed)));
        }
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_directional_tags_and_handles_unmapped_edges() {
        let mut records = MAGIC.to_vec();
        for (a, b, rank, forward, backward) in [
            (10_u64, 20_u64, 1, 60, 50),
            (10, 20, 2, 50, 80),
            (30, 40, 3, 100, 100),
        ] {
            records.extend(a.to_le_bytes());
            records.extend(b.to_le_bytes());
            records.extend([rank, forward, backward]);
        }
        let limits = SpeedLimits { records };
        assert_eq!(limits.get(10, 20), Some(60));
        assert_eq!(limits.get(20, 10), Some(80));
        assert_eq!(limits.get(30, 40), Some(100));
        assert_eq!(limits.get(10, 40), None);
        assert_eq!(SpeedLimits::default().get(10, 20), None);
    }

    #[test]
    fn rejects_missing_limit_file() {
        let error = SpeedLimits::load(Path::new("/dev/null/speed-limits.bin"))
            .err()
            .unwrap();
        assert!(error.to_string().contains("speed-limits.bin"));
    }
}
