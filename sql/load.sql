CREATE TABLE IF NOT EXISTS workspace.fleet.telemetry (
  vehicle_id INT COMMENT 'Fleet vehicle ID',
  ts TIMESTAMP COMMENT 'UTC reading instant',
  lat DOUBLE COMMENT 'WGS84 latitude',
  lon DOUBLE COMMENT 'WGS84 longitude',
  speed_kmh FLOAT COMMENT 'Observed speed in km/h',
  speed_limit_kmh SMALLINT COMMENT 'Mapped or inferred road limit in km/h',
  heading_deg FLOAT COMMENT 'Heading clockwise from north',
  odometer_km DOUBLE COMMENT 'Cumulative odometer in kilometres',
  fuel_pct FLOAT COMMENT 'Fuel remaining as percent of tank',
  engine_rpm SMALLINT COMMENT 'Engine revolutions per minute',
  coolant_temp_c FLOAT COMMENT 'Coolant temperature in Celsius',
  ignition BOOLEAN COMMENT 'Whether the engine is on',
  trip_id BIGINT COMMENT 'Trip leg ID when assigned',
  road_name STRING COMMENT 'OSM road name when known',
  state STRING COMMENT 'Driving, idling or parked'
) USING DELTA CLUSTER BY (vehicle_id, ts)
COMMENT 'Five-second ignition-on readings and parked heartbeats';

INSERT INTO workspace.fleet.telemetry
SELECT CAST(vehicle_id AS INT),
       CAST(ts AS TIMESTAMP),
       CAST(lat AS DOUBLE),
       CAST(lon AS DOUBLE),
       CAST(speed_kmh AS FLOAT),
       CAST(speed_limit_kmh AS SMALLINT),
       CAST(heading_deg AS FLOAT),
       CAST(odometer_km AS DOUBLE),
       CAST(fuel_pct AS FLOAT),
       CAST(engine_rpm AS SMALLINT),
       CAST(coolant_temp_c AS FLOAT),
       CAST(ignition AS BOOLEAN),
       CAST(trip_id AS BIGINT),
       CAST(road_name AS STRING),
       CAST(state AS STRING)
FROM parquet.`__RAW_RUN__/telemetry`;

CREATE TABLE IF NOT EXISTS workspace.fleet.vehicles (
  vehicle_id INT COMMENT 'Fleet vehicle ID',
  depot_id INT COMMENT 'Home depot ID',
  driver_id INT COMMENT 'Assigned driver ID',
  vehicle_type STRING COMMENT 'Fleet category',
  rego STRING COMMENT 'Synthetic registration plate',
  vin STRING COMMENT 'Synthetic vehicle identifier',
  make STRING COMMENT 'Vehicle make',
  model STRING COMMENT 'Vehicle model',
  model_year SMALLINT COMMENT 'Model year',
  fuel_type STRING COMMENT 'Fuel type',
  tank_l FLOAT COMMENT 'Tank capacity in litres'
) USING DELTA
COMMENT 'Synthetic fleet vehicles';

INSERT INTO workspace.fleet.vehicles
SELECT CAST(vehicle_id AS INT),
       CAST(depot_id AS INT),
       CAST(driver_id AS INT),
       CAST(vehicle_type AS STRING),
       CAST(rego AS STRING),
       CAST(vin AS STRING),
       CAST(make AS STRING),
       CAST(model AS STRING),
       CAST(model_year AS SMALLINT),
       CAST(fuel_type AS STRING),
       CAST(tank_l AS FLOAT)
FROM parquet.`__RAW_RUN__/vehicles.parquet`;

CREATE TABLE IF NOT EXISTS workspace.fleet.drivers (
  driver_id INT COMMENT 'Fleet driver ID',
  depot_id INT COMMENT 'Home depot ID',
  name STRING COMMENT 'Synthetic driver name',
  aggressiveness FLOAT COMMENT 'Simulated driving style factor'
) USING DELTA
COMMENT 'Synthetic fleet drivers';

INSERT INTO workspace.fleet.drivers
SELECT CAST(driver_id AS INT),
       CAST(depot_id AS INT),
       CAST(name AS STRING),
       CAST(aggressiveness AS FLOAT)
FROM parquet.`__RAW_RUN__/drivers.parquet`;

CREATE TABLE IF NOT EXISTS workspace.fleet.depots (
  depot_id INT COMMENT 'Fleet depot ID',
  name STRING COMMENT 'Depot name',
  state STRING COMMENT 'Australian state or territory',
  timezone STRING COMMENT 'IANA time zone',
  lat DOUBLE COMMENT 'WGS84 latitude',
  lon DOUBLE COMMENT 'WGS84 longitude'
) USING DELTA
COMMENT 'Fleet depot reference data';

INSERT INTO workspace.fleet.depots
SELECT CAST(depot_id AS INT),
       CAST(name AS STRING),
       CAST(state AS STRING),
       CAST(timezone AS STRING),
       CAST(lat AS DOUBLE),
       CAST(lon AS DOUBLE)
FROM parquet.`__RAW_RUN__/depots.parquet`;

CREATE TABLE IF NOT EXISTS workspace.fleet.stops (
  stop_id INT COMMENT 'Fleet stop ID',
  name STRING COMMENT 'Stop label',
  lat DOUBLE COMMENT 'WGS84 latitude',
  lon DOUBLE COMMENT 'WGS84 longitude'
) USING DELTA
COMMENT 'Road-snapped fleet destinations';

INSERT INTO workspace.fleet.stops
SELECT CAST(stop_id AS INT),
       CAST(name AS STRING),
       CAST(lat AS DOUBLE),
       CAST(lon AS DOUBLE)
FROM parquet.`__RAW_RUN__/stops.parquet`;

CREATE TABLE IF NOT EXISTS workspace.fleet.trips (
  trip_id BIGINT COMMENT 'Trip leg ID',
  run_id BIGINT COMMENT 'Shift run ID',
  vehicle_id INT COMMENT 'Fleet vehicle ID',
  driver_id INT COMMENT 'Fleet driver ID',
  origin_stop_id INT COMMENT 'Departure stop ID',
  destination_stop_id INT COMMENT 'Arrival stop ID',
  start_ts TIMESTAMP COMMENT 'UTC departure instant',
  end_ts TIMESTAMP COMMENT 'UTC arrival instant',
  distance_km DOUBLE COMMENT 'Leg distance in kilometres',
  route_duration_s FLOAT COMMENT 'OSRM nominal duration in seconds',
  fuel_used_l FLOAT COMMENT 'Fuel used on the leg in litres'
) USING DELTA
COMMENT 'Completed trip legs';

INSERT INTO workspace.fleet.trips
SELECT CAST(trip_id AS BIGINT),
       CAST(run_id AS BIGINT),
       CAST(vehicle_id AS INT),
       CAST(driver_id AS INT),
       CAST(origin_stop_id AS INT),
       CAST(destination_stop_id AS INT),
       CAST(start_ts AS TIMESTAMP),
       CAST(end_ts AS TIMESTAMP),
       CAST(distance_km AS DOUBLE),
       CAST(route_duration_s AS FLOAT),
       CAST(fuel_used_l AS FLOAT)
FROM parquet.`__RAW_RUN__/trips.parquet`;

CREATE TABLE IF NOT EXISTS workspace.fleet.events (
  ts TIMESTAMP COMMENT 'UTC event instant',
  vehicle_id INT COMMENT 'Fleet vehicle ID',
  trip_id BIGINT COMMENT 'Trip leg ID when assigned',
  event_type STRING COMMENT 'Event kind',
  lat DOUBLE COMMENT 'WGS84 latitude',
  lon DOUBLE COMMENT 'WGS84 longitude',
  value FLOAT COMMENT 'Kind-specific measurement',
  detail STRING COMMENT 'Human-readable event detail',
  fuel_station_id STRING COMMENT 'OSM node or way ID for refuelling',
  fuel_station_name STRING COMMENT 'OSM fuel station name',
  fuel_station_brand STRING COMMENT 'OSM fuel station brand'
) USING DELTA
COMMENT 'Simulator fleet events';

INSERT INTO workspace.fleet.events
SELECT CAST(ts AS TIMESTAMP),
       CAST(vehicle_id AS INT),
       CAST(trip_id AS BIGINT),
       CAST(event_type AS STRING),
       CAST(lat AS DOUBLE),
       CAST(lon AS DOUBLE),
       CAST(value AS FLOAT),
       CAST(detail AS STRING),
       CAST(fuel_station_id AS STRING),
       CAST(fuel_station_name AS STRING),
       CAST(fuel_station_brand AS STRING)
FROM parquet.`__RAW_RUN__/events.parquet`;

CREATE TABLE IF NOT EXISTS workspace.fleet.maintenance (
  ts TIMESTAMP COMMENT 'UTC maintenance instant',
  vehicle_id INT COMMENT 'Fleet vehicle ID',
  depot_id INT COMMENT 'Service depot ID',
  odometer_km DOUBLE COMMENT 'Odometer in kilometres',
  maintenance_type STRING COMMENT 'Service or repair category',
  description STRING COMMENT 'Maintenance detail',
  downtime_s INT COMMENT 'Downtime in seconds'
) USING DELTA
COMMENT 'Synthetic vehicle maintenance records';

INSERT INTO workspace.fleet.maintenance
SELECT CAST(ts AS TIMESTAMP),
       CAST(vehicle_id AS INT),
       CAST(depot_id AS INT),
       CAST(odometer_km AS DOUBLE),
       CAST(maintenance_type AS STRING),
       CAST(description AS STRING),
       CAST(downtime_s AS INT)
FROM parquet.`__RAW_RUN__/maintenance.parquet`;

CREATE TABLE IF NOT EXISTS workspace.fleet.fuel_stations (
  fuel_station_id STRING COMMENT 'OSM node or way ID',
  stop_id INT COMMENT 'Fleet stop ID',
  name STRING COMMENT 'Tagged station name',
  brand STRING COMMENT 'Tagged station brand',
  lat DOUBLE COMMENT 'OSM WGS84 latitude',
  lon DOUBLE COMMENT 'OSM WGS84 longitude',
  truck_lat DOUBLE COMMENT 'Truck-road snapped latitude if available',
  truck_lon DOUBLE COMMENT 'Truck-road snapped longitude if available',
  diesel BOOLEAN COMMENT 'Diesel not explicitly unavailable',
  truck_access BOOLEAN COMMENT 'Truck access not explicitly prohibited',
  truck_facilities BOOLEAN COMMENT 'Tagged truck access or facilities'
) USING DELTA
COMMENT 'Public OSM fuel stations snapped into the fleet catalog';

INSERT INTO workspace.fleet.fuel_stations
SELECT CAST(fuel_station_id AS STRING),
       CAST(stop_id AS INT),
       CAST(name AS STRING),
       CAST(brand AS STRING),
       CAST(lat AS DOUBLE),
       CAST(lon AS DOUBLE),
       CAST(truck_lat AS DOUBLE),
       CAST(truck_lon AS DOUBLE),
       CAST(diesel AS BOOLEAN),
       CAST(truck_access AS BOOLEAN),
       CAST(truck_facilities AS BOOLEAN)
FROM parquet.`__RAW_RUN__/fuel_stations.parquet`;

OPTIMIZE workspace.fleet.telemetry;
