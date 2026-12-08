import { useSyncExternalStore } from 'react'

export type LiveEvent = {
  vehicle_id: number; ts_ms: number; event_type: string; lat: number; lon: number
  value: number | null; detail: string | null; fuel_station_name: string | null
}

export const eventKey = (e: LiveEvent) => `${e.vehicle_id}:${e.ts_ms}:${e.event_type}`
const MAX = 200
/** A refuel_start older than this without a matching refuel is treated as finished (missed completion event). */
export const REFUEL_STALE_MS = 20 * 60 * 1000
const FUEL_EVENTS = new Set(['refuel_start', 'refuel'])

/** Dot colours for the live feed and vehicle history. */
export const EVENT_TONE: Record<string, string> = {
  harsh_brake: 'bg-red-500', harsh_accel: 'bg-orange-500', speeding: 'bg-amber-500',
  refuel_start: 'bg-sky-400', refuel: 'bg-sky-600', low_fuel: 'bg-rose-500',
  geofence_enter: 'bg-emerald-500', geofence_exit: 'bg-slate-400',
}

const LABELS: Record<string, string> = { refuel_start: 'Refuelling', refuel: 'Refuelled', low_fuel: 'Low fuel' }
export const eventLabel = (type: string) => LABELS[type] ?? type.replace(/_/g, ' ')

type DetailSource = Pick<LiveEvent, 'event_type' | 'value' | 'fuel_station_name'>
/** Short secondary text: station and litres for refuels, fuel level for low fuel, km/h over for speeding. */
export function eventDetail(e: DetailSource): string {
  const station = e.fuel_station_name?.trim() || ''
  const value = e.value !== null && Number.isFinite(e.value) ? e.value : null
  switch (e.event_type) {
    case 'refuel_start': return station
    case 'refuel': return [station, value !== null && value > 0 ? `+${Math.round(value)} L` : ''].filter(Boolean).join(' · ')
    case 'low_fuel': return value !== null ? `${Math.round(value)}%` : ''
    case 'speeding': return value ? `${Math.round(value)} km/h` : ''
    default: return station
  }
}

/** True when the vehicle's latest fuel event is a recent refuel_start with no completion yet. */
export const isRefuelling = (latest: LiveEvent | undefined, nowMs: number) =>
  !!latest && latest.event_type === 'refuel_start' && nowMs - latest.ts_ms < REFUEL_STALE_MS

class EventStore {
  events: LiveEvent[] = []
  /** Latest refuel_start/refuel per vehicle, fed by the server's fuel state (survives the 200-event window). */
  fuel = new Map<number, LiveEvent>()
  private seen = new Set<string>()
  private listeners = new Set<() => void>()
  private ws: WebSocket | null = null
  private retry: ReturnType<typeof setTimeout> | undefined
  /** Bumped by connect()/close() so a socket/timer from an earlier mount can't reconnect (React StrictMode mounts twice). */
  private gen = 0

  subscribe = (fn: () => void) => { this.listeners.add(fn); return () => { this.listeners.delete(fn) } }
  snapshot = () => this.events
  fuelSnapshot = () => this.fuel

  private add(rows: LiveEvent[]) {
    const fresh = rows.filter(r => !this.seen.has(eventKey(r)))
    if (!fresh.length) return false
    fresh.forEach(r => this.seen.add(eventKey(r)))
    this.events = [...fresh.reverse(), ...this.events].sort((a, b) => b.ts_ms - a.ts_ms).slice(0, MAX)
    if (this.seen.size > MAX * 4) this.seen = new Set(this.events.map(eventKey))
    return true
  }

  private trackFuel(rows: LiveEvent[]) {
    let next: Map<number, LiveEvent> | null = null
    for (const r of rows) {
      if (!FUEL_EVENTS.has(r.event_type)) continue
      const prev = (next ?? this.fuel).get(r.vehicle_id)
      if (prev && (prev.ts_ms > r.ts_ms || (prev.ts_ms === r.ts_ms && prev.event_type === r.event_type))) continue
      next ??= new Map(this.fuel)
      next.set(r.vehicle_id, r)
    }
    if (!next) return false
    const newest = Math.max(...Array.from(next.values(), e => e.ts_ms))
    for (const [id, e] of next) if (newest - e.ts_ms > 3 * REFUEL_STALE_MS) next.delete(id)
    this.fuel = next
    return true
  }

  /** Applies one socket message ({events, fuel?, append?}); exported for tests. */
  ingest(message: { events?: LiveEvent[]; fuel?: LiveEvent[] }) {
    const events = message.events ?? []
    const added = this.add(events)
    const fuel = this.trackFuel([...(message.fuel ?? []), ...events])
    if (added || fuel) this.listeners.forEach(f => f())
  }

  connect() {
    this.close()
    const gen = this.gen
    const proto = location.protocol === 'https:' ? 'wss' : 'ws'
    const ws = new WebSocket(`${proto}://${location.host}/api/events/ws`)
    ws.onmessage = m => {
      if (gen !== this.gen) return
      try { this.ingest(JSON.parse(m.data)) } catch (e) { console.warn('bad event message', e) }
    }
    ws.onclose = () => { if (gen === this.gen) this.retry = setTimeout(() => { if (gen === this.gen) this.connect() }, 2000) }
    this.ws = ws
  }

  close() {
    this.gen++
    clearTimeout(this.retry)
    const ws = this.ws
    this.ws = null
    if (!ws) return
    if (ws.readyState === WebSocket.CONNECTING) ws.onopen = () => ws.close(); else ws.close()
  }
}

export { EventStore }
export const liveEvents = new EventStore()
import.meta.hot?.dispose(() => liveEvents.close())
export const useLiveEvents = () => useSyncExternalStore(liveEvents.subscribe, liveEvents.snapshot)
/** Latest fuel event per vehicle; combine with isRefuelling(latest, simNow). */
export const useFuelEvents = () => useSyncExternalStore(liveEvents.subscribe, liveEvents.fuelSnapshot)
