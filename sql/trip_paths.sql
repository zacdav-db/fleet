CREATE TABLE IF NOT EXISTS workspace.fleet.trip_paths (
  trip_id BIGINT COMMENT 'Completed trip leg ID',
  vehicle_id INT COMMENT 'Fleet vehicle ID',
  start_ts TIMESTAMP COMMENT 'UTC departure time',
  end_ts TIMESTAMP COMMENT 'UTC arrival time',
  polyline STRING COMMENT 'Simplified path encoded as polyline6, latitude then longitude',
  point_ts_ms ARRAY<BIGINT> COMMENT 'UTC Unix milliseconds, aligned with decoded vertices'
) USING DELTA CLUSTER BY (vehicle_id, start_ts)
COMMENT 'Completed trip paths simplified for history replay';

INSERT OVERWRITE workspace.fleet.trip_paths
SELECT trip_id, vehicle_id, start_ts, end_ts, polyline, point_ts_ms
FROM parquet.`__RAW_RUN__/trip_paths.parquet`;
