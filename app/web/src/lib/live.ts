export const STATES = ['driving', 'idling', 'parked'] as const

export type Frame = {
  n: number; ts: Float64Array; lat: Float64Array; lon: Float64Array; ids: Uint32Array
  speed: Float32Array; heading: Float32Array; fuel: Float32Array; state: Uint8Array
  /** Server wall clock (ms) when the frame was encoded. */
  serverMs: number
}

export function decodeFrame(buf: ArrayBuffer): Frame {
  const view = new DataView(buf)
  const n = view.getUint32(0, true)
  const serverMs = buf.byteLength >= 16 ? view.getFloat64(8, true) : 0
  let o = 16
  const f64 = () => { const a = new Float64Array(buf, o, n); o += 8 * n; return a }
  const ts = f64(), lat = f64(), lon = f64()
  const ids = new Uint32Array(buf, o, n); o += 4 * n
  const f32 = () => { const a = new Float32Array(buf, o, n); o += 4 * n; return a }
  const speed = f32(), heading = f32(), fuel = f32()
  const state = new Uint8Array(buf, o, n)
  return { n, ts, lat, lon, ids, speed, heading, fuel, state, serverMs }
}

/** Human lag for the status pill: minutes, then hours, then days. */
export function fmtLag(ms: number) {
  const min = ms / 60_000
  if (min < 90) return `${Math.max(1, Math.round(min))} min`
  const h = min / 60
  return h < 48 ? `${h.toFixed(h < 10 ? 1 : 0)} h` : `${Math.round(h / 24)} days`
}

/** Lag beyond which the map warns that the feed is behind. Parked vehicles only heartbeat every 5 min. */
export const STALE_MS = 2 * 60 * 1000
const STALE_PARKED_MS = 6 * 60 * 1000

/**
 * How far the newest vehicle reading trails real time: the server's own lag (server clock minus newest
 * reading) plus how long ago that frame arrived, so a frozen backend also shows as stale.
 */
export function feedLag(frame: Frame | null, receivedAt: number, now = Date.now()) {
  if (!frame || frame.n === 0 || !frame.serverMs) return null
  let newest = 0, moving = false
  for (let i = 0; i < frame.n; i++) {
    if (frame.ts[i] > newest) newest = frame.ts[i]
    if (frame.state[i] !== 2) moving = true
  }
  const lagMs = Math.max(0, frame.serverMs - newest) + Math.max(0, now - receivedAt)
  return { lagMs, stale: lagMs > (moving ? STALE_MS : STALE_PARKED_MS) }
}

/** Tween length until the real cadence of new simulation frames has been measured. */
const TWEEN_MS = 5000
const shortestArc = (a: number, b: number) => ((b - a + 540) % 360) - 180

/** Holds live vehicle state outside React; the map pulls typed arrays every animation frame. */
export class LiveStore {
  frame: Frame | null = null
  version = 0
  positionVersion = 0
  receivedAt = 0
  connected = false
  /** Date.now() when the socket last dropped (0 while connected); used to delay the reconnecting notice. */
  disconnectedAt = 0
  index = new Map<number, number>()
  // Float64: Float32 quantises longitudes around 150° to ~1.5 m steps, visible as stair-step jitter at street zoom.
  positions = new Float64Array(0)
  /** Mesh yaw in degrees (-heading), unwrapped so it always turns along the shortest arc. */
  angles = new Float64Array(0)
  opacity = new Uint8Array(0)
  private from = new Float64Array(0)
  private to = new Float64Array(0)
  private fromAngles = new Float64Array(0)
  private toAngles = new Float64Array(0)
  private t0 = 0
  /** Measured gap between frames that carry new simulation time (EMA); used as the tween length. */
  private tweenMs = TWEEN_MS
  private lastSimTs = -1
  private visible: Set<number> | null = null
  private listeners = new Set<() => void>()
  private ws: WebSocket | null = null
  private retry: ReturnType<typeof setTimeout> | undefined
  /** Bumped by connect()/close(); sockets and timers from an older generation are ignored (React StrictMode mounts twice). */
  private gen = 0
  private settled = true

  subscribe = (fn: () => void) => { this.listeners.add(fn); return () => { this.listeners.delete(fn) } }
  getVersion = () => this.version

  connect() {
    this.close()
    const gen = this.gen
    // Snapshot for a fast first paint; ignored if the socket already delivered a (newer) frame.
    fetch('/api/live').then(r => r.arrayBuffer()).then(b => { if (gen === this.gen && !this.frame && b.byteLength > 16) this.ingest(b) }).catch(() => {})
    const open = (delay: number) => {
      if (gen !== this.gen) return
      const proto = location.protocol === 'https:' ? 'wss' : 'ws'
      const ws = new WebSocket(`${proto}://${location.host}/api/live/ws`)
      ws.binaryType = 'arraybuffer'
      ws.onopen = () => { if (gen !== this.gen) return; this.connected = true; this.disconnectedAt = 0; delay = 500; this.emit() }
      ws.onmessage = e => { if (gen === this.gen) this.ingest(e.data as ArrayBuffer) }
      ws.onclose = () => {
        if (gen !== this.gen) return
        this.ws = null
        this.connected = false
        this.disconnectedAt ||= Date.now()
        this.retry = setTimeout(() => open(Math.min(delay * 2, 10000)), delay)
        this.emit()
      }
      this.ws = ws
    }
    open(500)
  }

  close() {
    this.gen++
    clearTimeout(this.retry)
    this.retry = undefined
    const ws = this.ws
    this.ws = null
    // Closing a CONNECTING socket logs a browser warning; let it finish opening, then close it.
    if (ws?.readyState === WebSocket.CONNECTING) ws.onopen = () => ws.close(); else ws?.close()
    if (this.connected) { this.connected = false; this.emit() }
  }

  setVisible(ids: Set<number> | null) { this.visible = ids; this.updateOpacity() }

  private ingest(buf: ArrayBuffer) {
    const f = decodeFrame(buf)
    const now = performance.now()
    const sameShape = !!this.frame && this.frame.n === f.n && this.frame.ids.every((v, i) => v === f.ids[i])
    let simTs = 0
    for (let i = 0; i < f.n; i++) if (f.ts[i] > simTs) simTs = f.ts[i]
    // The socket re-sends the latest snapshot every ~2 s while the simulation only advances every ~5 s. Restarting the
    // tween on those repeats made every vehicle lurch and stall (speed decays, then jumps on each repeat). Repeats
    // only refresh state/colours; the running tween keeps heading for the same target.
    if (sameShape && simTs === this.lastSimTs) {
      this.frame = f
      this.receivedAt = Date.now()
      this.updateOpacity()
      this.emit()
      return
    }
    if (sameShape && this.lastSimTs > 0) {
      const gap = now - this.t0
      if (gap > 500 && gap < 30000) this.tweenMs = this.tweenMs * 0.7 + gap * 0.3
    }
    this.lastSimTs = simTs
    if (sameShape) {
      this.tick(now)
      this.from = Float64Array.from(this.positions)
      this.fromAngles = Float64Array.from(this.angles)
    } else {
      this.from = new Float64Array(2 * f.n)
      for (let i = 0; i < f.n; i++) { this.from[2 * i] = f.lon[i]; this.from[2 * i + 1] = f.lat[i] }
      this.index = new Map(Array.from(f.ids, (id, i) => [id, i]))
      this.positions = Float64Array.from(this.from) // not zeros: position() may be read before the next tick
      this.fromAngles = Float64Array.from(f.heading, h => -h)
      this.angles = Float64Array.from(this.fromAngles)
    }
    this.to = new Float64Array(2 * f.n)
    this.toAngles = new Float64Array(f.n)
    for (let i = 0; i < f.n; i++) {
      this.to[2 * i] = f.lon[i]; this.to[2 * i + 1] = f.lat[i]
      // Turn along the shortest arc (359° → 1° is a 2° turn, not a spin), in step with the position tween.
      this.toAngles[i] = this.fromAngles[i] + shortestArc(this.fromAngles[i], -f.heading[i])
    }
    this.frame = f
    this.t0 = now
    this.settled = false
    this.receivedAt = Date.now()
    this.updateOpacity()
    this.emit()
  }

  private updateOpacity() {
    const f = this.frame
    if (!f) return
    if (this.opacity.length !== f.n) this.opacity = new Uint8Array(f.n)
    for (let i = 0; i < f.n; i++) this.opacity[i] = !this.visible || this.visible.has(f.ids[i]) ? 255 : 0
    this.version++
  }

  /** Interpolates positions and headings; returns true when the arrays changed. */
  tick(now: number): boolean {
    const n = this.frame?.n ?? 0
    if (n === 0 || this.settled) return false
    // Linear prev→next over the measured frame interval, capped at the reported position: no dead-reckoning past it,
    // so nothing overshoots and snaps back when the next frame lands (a late frame just holds the vehicle briefly).
    // Stretched 15% past the measured interval: frames land on a ~2 s socket tick, so gaps vary (4–6 s); finishing
    // slightly late keeps vehicles gliding into the next frame instead of stopping and restarting.
    const k = Math.min(1, (now - this.t0) / (this.tweenMs * 1.15))
    const p = this.positions
    for (let j = 0; j < 2 * n; j++) p[j] = this.from[j] + (this.to[j] - this.from[j]) * k
    const a = this.angles
    for (let i = 0; i < n; i++) a[i] = this.fromAngles[i] + (this.toAngles[i] - this.fromAngles[i]) * k
    this.positionVersion++
    // Settle only after writing the exact end positions (checking one vehicle's coords stalled the tween when it was parked).
    if (k >= 1) this.settled = true
    return true
  }

  position(id: number): [number, number] | null {
    const i = this.index.get(id)
    return i === undefined ? null : [this.positions[2 * i], this.positions[2 * i + 1]]
  }

  private emit() { this.version++; this.listeners.forEach(l => l()) }
}

export const live = new LiveStore()
// Dev HMR re-creates the singleton; drop the old instance's socket instead of leaking it.
import.meta.hot?.dispose(() => live.close())
