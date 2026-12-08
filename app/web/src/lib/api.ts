export type Vehicle = {
  vehicle_id: number; vehicle_type: string; rego: string; make: string; model: string; model_year: number
  fuel_type: string; tank_l: number; depot_id: number; depot: string; state: string; timezone: string; driver: string | null
}
export type Depot = { depot_id: number; name: string; state: string; timezone: string; lat: number; lon: number }
export type Daily = {
  local_date: string; km: number; drive_hours: number; idle_hours: number; parked_hours: number
  fuel_used_l: number; event_count: number; first_ts: string; last_ts: string
}
export type Trip = {
  trip_id: number; start_ts: string; end_ts: string; distance_km: number; fuel_used_l: number
  origin: string | null; destination: string | null; polyline: string | null; point_ts_ms: number[] | null
}
export type FleetEvent = {
  ts: string; event_type: string; lat: number; lon: number; value: number | null; detail: string | null
  fuel_station_name: string | null; fuel_station_brand: string | null
}
export type Maintenance = { ts: string; odometer_km: number; maintenance_type: string; description: string; downtime_s: number }

async function json<T>(url: string): Promise<T> {
  const r = await fetch(url)
  if (!r.ok) throw new Error(`${r.status} ${await r.text()}`)
  return r.json()
}

export const api = {
  fleet: () => json<{ vehicles: Vehicle[]; depots: Depot[] }>('/api/fleet'),
  daily: (id: number) => json<Daily[]>(`/api/vehicles/${id}/daily`),
  trips: (id: number, from: number, to: number) => json<Trip[]>(`/api/vehicles/${id}/trips?from=${from}&to=${to}`),
  events: (id: number, from: number, to: number) => json<FleetEvent[]>(`/api/vehicles/${id}/events?from=${from}&to=${to}`),
  maintenance: (id: number) => json<Maintenance[]>(`/api/vehicles/${id}/maintenance`),
}

export const ts = (s: string) => Date.parse(s.endsWith('Z') || /[+-]\d\d:\d\d$/.test(s) ? s : s + 'Z')
