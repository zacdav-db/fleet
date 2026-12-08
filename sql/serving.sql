CREATE TABLE IF NOT EXISTS workspace.fleet.vehicle_daily (
  vehicle_id INT COMMENT 'Fleet vehicle ID',
  local_date DATE COMMENT 'Calendar date in the home depot time zone',
  km DOUBLE COMMENT 'Distance from odometer changes in kilometres',
  drive_hours DOUBLE COMMENT 'Estimated hours driving',
  idle_hours DOUBLE COMMENT 'Estimated hours idling',
  parked_hours DOUBLE COMMENT 'Estimated hours parked',
  fuel_used_l DOUBLE COMMENT 'Estimated litres consumed from fuel-level decreases',
  event_count BIGINT COMMENT 'All events on the local date',
  event_counts MAP<STRING, BIGINT> COMMENT 'Counts by event type',
  first_ts TIMESTAMP COMMENT 'First telemetry timestamp on the local date',
  last_ts TIMESTAMP COMMENT 'Last telemetry timestamp on the local date'
) USING DELTA CLUSTER BY (vehicle_id, local_date)
COMMENT 'Daily fleet summaries in each home depot time zone';

INSERT OVERWRITE workspace.fleet.vehicle_daily
WITH fleet_zone AS (
  SELECT v.vehicle_id, v.tank_l, d.timezone
  FROM workspace.fleet.vehicles v JOIN workspace.fleet.depots d USING (depot_id)
), readings AS (
  SELECT vehicle_id, ts, state, odometer_km, fuel_pct,
         lead(ts) OVER w AS next_ts,
         lead(odometer_km) OVER w AS next_km,
         lead(fuel_pct) OVER w AS next_fuel_pct
  FROM workspace.fleet.telemetry
  WINDOW w AS (PARTITION BY vehicle_id ORDER BY ts)
), localized AS (
  SELECT r.*, z.tank_l, z.timezone,
         CAST(from_utc_timestamp(ts, timezone) AS DATE) AS local_date,
         CAST(from_utc_timestamp(coalesce(next_ts, ts), timezone) AS DATE) AS next_date
  FROM readings r JOIN fleet_zone z USING (vehicle_id)
), apportioned AS (
  SELECT vehicle_id, day AS local_date, state,
         IF(day = local_date, ts, NULL) AS sample_ts,
         greatest(0, unix_timestamp(least(
           next_ts, to_utc_timestamp(CAST(date_add(day, 1) AS TIMESTAMP), timezone)
         )) - unix_timestamp(greatest(
           ts, to_utc_timestamp(CAST(day AS TIMESTAMP), timezone)
         ))) AS seconds,
         unix_timestamp(next_ts) - unix_timestamp(ts) AS gap_s,
         greatest(0D, next_km - odometer_km) AS distance_km,
         greatest(0D, fuel_pct - next_fuel_pct) * tank_l / 100D AS litres
  FROM localized
  LATERAL VIEW explode(
    IF(next_date <> local_date AND unix_timestamp(next_ts) - unix_timestamp(ts) BETWEEN 1 AND 300,
       array(local_date, next_date), array(local_date))
  ) dates AS day
), days AS (
  SELECT vehicle_id, local_date,
         sum(IF(gap_s BETWEEN 1 AND 300, distance_km * seconds / gap_s, 0D)) AS km,
         sum(IF(state = 'driving' AND gap_s BETWEEN 1 AND 300, seconds, 0)) / 3600D AS drive_hours,
         sum(IF(state = 'idling' AND gap_s BETWEEN 1 AND 300, seconds, 0)) / 3600D AS idle_hours,
         sum(IF(state = 'parked' AND gap_s BETWEEN 1 AND 300, seconds, 0)) / 3600D AS parked_hours,
         sum(IF(gap_s BETWEEN 1 AND 300, litres * seconds / gap_s, 0D)) AS fuel_used_l,
         min(sample_ts) AS first_ts, max(sample_ts) AS last_ts
  FROM apportioned
  GROUP BY vehicle_id, local_date
), counts AS (
  SELECT vehicle_id, CAST(from_utc_timestamp(e.ts, z.timezone) AS DATE) AS local_date,
         e.event_type, count(*) AS n
  FROM workspace.fleet.events e JOIN fleet_zone z USING (vehicle_id)
  GROUP BY vehicle_id, local_date, e.event_type
), events AS (
  SELECT vehicle_id, local_date, sum(n) AS event_count,
         map_from_entries(collect_list(struct(event_type, n))) AS event_counts
  FROM counts GROUP BY vehicle_id, local_date
)
SELECT vehicle_id, local_date, coalesce(d.km, 0D), coalesce(d.drive_hours, 0D),
       coalesce(d.idle_hours, 0D), coalesce(d.parked_hours, 0D), coalesce(d.fuel_used_l, 0D),
       coalesce(e.event_count, 0L), coalesce(e.event_counts, CAST(map() AS MAP<STRING, BIGINT>)),
       d.first_ts, d.last_ts
FROM days d FULL OUTER JOIN events e USING (vehicle_id, local_date);
