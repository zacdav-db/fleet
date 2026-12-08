import assert from 'node:assert/strict'
import { test } from 'node:test'
import { EventStore, eventDetail, eventLabel, isRefuelling, REFUEL_STALE_MS } from '../src/lib/events.ts'
import { decodeFrame, feedLag, fmtLag } from '../src/lib/live.ts'

const ev = (vehicle_id, ts_ms, event_type, extra = {}) =>
  ({ vehicle_id, ts_ms, event_type, lat: 0, lon: 0, value: null, detail: null, fuel_station_name: null, ...extra })

test('labels and details for fuel events', () => {
  assert.equal(eventLabel('refuel_start'), 'Refuelling')
  assert.equal(eventLabel('harsh_brake'), 'harsh brake')
  assert.equal(eventDetail(ev(1, 0, 'refuel_start', { fuel_station_name: 'BP Kewdale' })), 'BP Kewdale')
  assert.equal(eventDetail(ev(1, 0, 'refuel', { fuel_station_name: 'Sydney depot', value: 41.6 })), 'Sydney depot · +42 L')
  assert.equal(eventDetail(ev(1, 0, 'low_fuel', { value: 14.6 })), '15%')
  assert.equal(eventDetail(ev(1, 0, 'speeding', { value: 12.2 })), '12 km/h')
})

test('refuelling comes from the latest fuel event, survives the recent window, and expires', () => {
  const store = new EventStore()
  store.ingest({ events: [], fuel: [ev(7, 1000, 'refuel_start', { fuel_station_name: 'Ampol' })] })
  store.ingest({ events: Array.from({ length: 300 }, (_, i) => ev(100 + i, 2000 + i, 'speeding')), append: true })
  assert.equal(store.events.length, 200)
  assert.ok(isRefuelling(store.fuel.get(7), 1000 + 60_000))
  assert.ok(!isRefuelling(store.fuel.get(7), 1000 + REFUEL_STALE_MS + 1))
  store.ingest({ events: [ev(7, 900, 'refuel')] }) // older completion must not override
  assert.equal(store.fuel.get(7).event_type, 'refuel_start')
  store.ingest({ events: [ev(7, 5000, 'refuel', { value: 40 })] })
  assert.ok(!isRefuelling(store.fuel.get(7), 5001))
})

function frame(rows, serverMs) {
  const n = rows.length, buf = new ArrayBuffer(16 + n * (8 * 3 + 4 + 4 * 3 + 1)), view = new DataView(buf)
  view.setUint32(0, n, true); view.setUint32(4, 1, true); view.setFloat64(8, serverMs, true)
  let o = 16
  for (const k of ['ts', 'lat', 'lon']) for (const r of rows) { view.setFloat64(o, r[k] ?? 0, true); o += 8 }
  for (const r of rows) { view.setUint32(o, r.id, true); o += 4 }
  for (const k of ['speed', 'heading', 'fuel']) for (const r of rows) { view.setFloat32(o, r[k] ?? 0, true); o += 4 }
  for (const r of rows) view.setUint8(o++, r.state)
  return decodeFrame(buf)
}

test('feed lag uses the server clock and tolerates parked-only heartbeats', () => {
  const now = 10_000_000
  const moving = frame([{ id: 1, ts: now - 30_000, state: 0 }, { id: 2, ts: now - 400_000, state: 2 }], now)
  assert.equal(moving.serverMs, now)
  assert.deepEqual(feedLag(moving, now, now), { lagMs: 30_000, stale: false })
  assert.equal(feedLag(moving, now - 200_000, now).stale, true) // frames stopped arriving
  const parked = frame([{ id: 1, ts: now - 280_000, state: 2 }], now)
  assert.equal(feedLag(parked, now, now).stale, false)
  assert.equal(feedLag(frame([], now), now, now), null)
  assert.equal(fmtLag(7 * 60_000), '7 min')
  assert.equal(fmtLag(3 * 3_600_000), '3.0 h')
})
