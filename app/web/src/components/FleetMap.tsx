import { AmbientLight, DirectionalLight, LightingEffect, type AccessorContext } from '@deck.gl/core'
import { TripsLayer } from '@deck.gl/geo-layers'
import { PathLayer, ScatterplotLayer, TextLayer } from '@deck.gl/layers'
import { MapboxOverlay } from '@deck.gl/mapbox'
import { LocateFixed } from 'lucide-react'
import maplibregl from 'maplibre-gl'
import { useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import type { Depot, Vehicle } from '@/lib/api'
import { configureFleetBasemap, type Basemap } from '@/lib/basemap'
import { cityVehicles } from '@/lib/cityVehicles'
import { isRefuelling, liveEvents, type LiveEvent } from '@/lib/events'
import { live } from '@/lib/live'
import type { StateColors } from '@/lib/palettes'
import { applyFleetTheme, MAP_THEMES, type MapThemeId } from '@/lib/fleetTheme'
import type { VehicleShape } from '@/lib/vehicleMeshes'

export type ReplayPath = { path: [number, number][]; timestamps: number[]; tripId: number }
/** Fly to a vehicle (then live-follow it) or, with lon/lat, to an event location (pulsed). */
export type MapFocus = { id: number; lon?: number; lat?: number; nonce: number }

export type MapScene = {
  selectedId: number | null
  paths: ReplayPath[]
  replayTime: number | null
  replayRun: number
  focus: MapFocus | null
  depots: Depot[]
  vehicles: Vehicle[] | undefined
  statusColors: StateColors
}

const TYPES: VehicleShape[] = ['van', 'truck', 'field_service']
const shapeFor = (type?: string): VehicleShape => type === 'truck' || type === 'field_service' ? type : 'van'
const BASE_STYLE = 'https://tiles.openfreemap.org/styles/positron'
type VehicleMarker = { index: number; id: number; type: VehicleShape; rego?: string; replay?: boolean }
const VIEWPORT_INTERVAL_MS = 80
const sameMarkers = (a: VehicleMarker[], b: VehicleMarker[]) => a.length === b.length && a.every((marker, i) => marker === b[i])

/** Screen-space offset that centres the followed vehicle in the gap between the sidebar (left) and vehicle panel (right). */
const FOLLOW_OFFSET: [number, number] = [-30, -24]
const FOLLOW_ZOOM = 15 // replay starts at street level; the user can zoom freely afterwards
/** Replay seconds either side of "now" used to measure the direction of travel (smooths GPS/route jitter). */
const HEADING_WINDOW_S = 6
/** Below this chord length (m) the vehicle counts as stationary and keeps its last heading. */
const STATIONARY_M = 8
/** Depot names appear from this zoom (street level, where the yard and its parked vehicles are visible). */
const DEPOT_LABEL_ZOOM = 12
const depotLabel = (name: string) => /depot/i.test(name) ? name : `${name} depot`

/** Position along one trip at replay time t (clamped to the trip). */
function positionInTrip(p: ReplayPath, t: number): [number, number] {
  const ts = p.timestamps, pts = p.path, n = pts.length
  if (t <= ts[0]) return pts[0]
  if (t >= ts[n - 1]) return pts[n - 1]
  let lo = 0, hi = n - 1
  while (hi - lo > 1) { const m = (lo + hi) >> 1; if (ts[m] <= t) lo = m; else hi = m }
  const k = ts[hi] === ts[lo] ? 0 : (t - ts[lo]) / (ts[hi] - ts[lo])
  const a = pts[lo], b = pts[hi]
  return [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
}

/** Mesh yaw (deg, counter-clockwise, 0 = nose north) from a to b, or null if they are too close to tell. */
function travelYaw(a: [number, number], b: [number, number]): number | null {
  const dx = (b[0] - a[0]) * Math.cos(a[1] * Math.PI / 180) * 111_320, dy = (b[1] - a[1]) * 111_320
  return Math.hypot(dx, dy) < STATIONARY_M ? null : Math.atan2(dy, dx) * 180 / Math.PI - 90
}

/** Replayed vehicle position + raw travel yaw (null = stationary); holds at the last trip end between trips. */
function replayHead(paths: ReplayPath[], t: number): { position: [number, number]; yaw: number | null } | null {
  let trip: ReplayPath | null = null
  for (const p of paths) {
    if (p.path.length === 0) continue
    if (!trip || t >= p.timestamps[0]) trip = p
    if (t <= p.timestamps[p.timestamps.length - 1]) break
  }
  if (!trip) return null
  const ts = trip.timestamps, first = ts[0], last = ts[ts.length - 1]
  const tt = Math.min(last, Math.max(first, t))
  // Window clamped inside the trip; at the trip ends it looks one-sided so parked vehicles keep their arrival heading.
  const yaw = travelYaw(positionInTrip(trip, Math.max(first, tt - HEADING_WINDOW_S)), positionInTrip(trip, Math.min(last, tt + HEADING_WINDOW_S)))
    ?? (tt >= last ? travelYaw(positionInTrip(trip, last - 4 * HEADING_WINDOW_S), trip.path[trip.path.length - 1]) : null)
    ?? (tt <= first ? travelYaw(trip.path[0], positionInTrip(trip, first + 4 * HEADING_WINDOW_S)) : null)
  return { position: positionInTrip(trip, tt), yaw }
}

/** Shortest signed angle (deg) from a to b. */
const angleDelta = (a: number, b: number) => ((b - a + 540) % 360) - 180

export function FleetMap({ scene, onSelect, basemap, theme }: { scene: MapScene; onSelect: (id: number | null) => void; basemap: Basemap; theme: MapThemeId }) {
  const container = useRef<HTMLDivElement>(null)
  const sceneRef = useRef(scene)
  const mapRef = useRef<maplibregl.Map | null>(null)
  const onSelectRef = useRef(onSelect)
  const resumeRef = useRef<() => void>(() => {})
  const setAppearanceRef = useRef<(basemap: Basemap, theme: MapThemeId) => void>(() => {})
  const fittedPaths = useRef<ReplayPath[]>([])
  const [following, setFollowing] = useState(true)
  sceneRef.current = scene
  onSelectRef.current = onSelect

  useEffect(() => {
    const map = new maplibregl.Map({
      container: container.current!,
      style: BASE_STYLE,
      center: [134, -28],
      zoom: 3.7,
      attributionControl: { compact: true },
      maxPitch: 70,
      maxTileCacheSize: 384,
      maxTileCacheZoomLevels: 8,
    })
    map.addControl(new maplibregl.NavigationControl({ visualizePitch: true }), 'bottom-right')
    let activeBasemap: Basemap = 'map'
    let activeTheme: MapThemeId = 'sand'
    let applyBasemap: ((basemap: Basemap) => void) | undefined
    setAppearanceRef.current = (nextBasemap, nextTheme) => {
      activeBasemap = nextBasemap
      activeTheme = nextTheme
      if (!applyBasemap) return
      applyBasemap(activeBasemap)
      applyFleetTheme(map, activeTheme, activeBasemap === 'satellite')
    }
    map.on('style.load', () => {
      applyFleetTheme(map, activeTheme, false, true)
      applyBasemap = configureFleetBasemap(map)
      applyBasemap(activeBasemap)
      if (activeBasemap === 'satellite') applyFleetTheme(map, activeTheme, true)
    })
    const lighting = new LightingEffect({
      ambient: new AmbientLight({ intensity: 0.65 }),
      sun: new DirectionalLight({ intensity: 1.6, direction: [1, 1, -2] }),
    })
    const overlay = new MapboxOverlay({ interleaved: false, layers: [], effects: [lighting] })
    map.addControl(overlay as unknown as maplibregl.IControl)
    mapRef.current = map
    if (import.meta.env.MODE === 'benchmark') Object.assign(window, { __dbg: { map, overlay } })
    let gestureCentered = false
    const setGestureCenter = (on: boolean) => {
      if (gestureCentered === on) return
      gestureCentered = on
      const options = on ? { around: 'center' as const } : undefined
      map.scrollZoom.disable()
      map.touchZoomRotate.disable()
      map.scrollZoom.enable(options)
      map.touchZoomRotate.enable(options)
    }
    let raf = 0
    let lastVersion = -1
    let lastScene: MapScene | null = null
    let atCityZoom = false
    let lastMetersPerPixel = 0
    let street: typeof import('@/lib/vehicleMeshes') | undefined
    let streetRequested = false
    let vehicles: Vehicle[] | undefined
    let byId = new Map<number, Vehicle>()
    let markers: VehicleMarker[] = []
    const groups: Record<VehicleShape, VehicleMarker[]> = { van: [], truck: [], field_service: [] }
    let labels: VehicleMarker[] = []
    let viewportDirty = true
    let lastViewport = -Infinity
    const invalidateViewport = () => { viewportDirty = true }
    map.on('move', invalidateViewport)
    map.on('resize', invalidateViewport)
    let depotsLayer: ScatterplotLayer<Depot> | undefined
    let lastFuel: Map<number, LiveEvent> | null = null
    let refuelMarkers: VehicleMarker[] = []
    let lastDepotLabels = false
    let pathsLayer: PathLayer<ReplayPath> | undefined
    // Camera follow — the replayed vehicle during a replay, otherwise the selected live vehicle. Following only
    // re-centres (one jumpTo per animation frame on the same interpolated position the layers draw), so the user keeps
    // control of zoom (wheel/pinch), pitch and rotation. Only a deliberate drag-pan pauses it; "Re-center" resumes.
    // During replays the bearing also eases toward the direction of travel ("chase cam") until the user rotates.
    let follow = false
    let mode: 'replay' | 'live' | null = null
    let chase = true
    let glide: 'pending' | 'flying' | null = null
    let glideStreet = true // the glide that starts following drops to street level
    let downPoint: { x: number; y: number } | null = null
    let gestureUntil = 0
    let lastNow = 0
    let head: { position: [number, number]; yaw: number } | null = null
    let target: { position: [number, number]; yaw: number } | null = null
    let yawSmooth: number | null = null
    let lastReplayTime: number | null = null
    let pulse: { position: [number, number]; until: number } | null = null
    const setFollow = (on: boolean) => {
      if (follow !== on) {
        follow = on
        // While following, zoom around the screen centre so wheel/pinch zooms keep the vehicle in place.
        setGestureCenter(on)
      }
      setFollowing(on || mode === null)
    }
    const startFollow = (street: boolean) => { setFollow(true); chase = true; glide = 'pending'; glideStreet = street }
    resumeRef.current = () => startFollow(false)
    map.on('dragstart', e => { if (e.originalEvent) setFollow(false) })
    map.on('moveend', () => { if (glide === 'flying') glide = null })
    // Zoom/rotate/pitch gestures keep following, but the camera must not fight them mid-gesture.
    const busy = (e: { originalEvent?: Event }) => { if (e.originalEvent) gestureUntil = performance.now() + 250 }
    for (const k of ['zoom', 'rotate', 'pitch', 'wheel'] as const) map.on(k, busy)
    map.on('rotate', e => { if (e.originalEvent) chase = false })
    // Do not let jumpTo reset drag-pan before the pointer crosses its click tolerance.
    let held = false
    const canvasEl = map.getCanvasContainer()
    const hold = () => { held = true }
    const release = () => { if (held) { held = false; gestureUntil = performance.now() + 250 } }
    canvasEl.addEventListener('pointerdown', hold)
    window.addEventListener('pointerup', release)
    window.addEventListener('pointercancel', release)

    /** Per-frame camera follow: keeps the target at the focus point (and eases the bearing during replays). */
    const followCamera = (now: number, dt: number) => {
      if (!target || !follow || held || now < gestureUntil || glide === 'flying') return
      const chasing = chase && mode === 'replay'
      const targetBearing = -target.yaw
      if (glide === 'pending') {
        map.stop()
        glide = 'flying'
        map.flyTo({
          center: target.position, offset: FOLLOW_OFFSET, speed: 1.8, maxDuration: 2200, essential: true,
          ...(chasing ? { bearing: targetBearing } : {}),
          ...(glideStreet ? { zoom: Math.max(FOLLOW_ZOOM, Math.min(map.getZoom(), 16.5)), pitch: Math.max(map.getPitch(), 55) } : {}),
        })
        return
      }
      const el = map.getContainer(), w = el.clientWidth, h = el.clientHeight
      const pt = map.project(target.position)
      const dx = pt.x - (w / 2 + FOLLOW_OFFSET[0]), dy = pt.y - (h / 2 + FOLLOW_OFFSET[1])
      const bearing = map.getBearing()
      const turn = chasing ? angleDelta(bearing, targetBearing) * (1 - Math.exp(-dt / 1.2)) : 0
      if (Math.abs(dx) < 0.05 && Math.abs(dy) < 0.05 && Math.abs(turn) < 0.01) return
      if (Math.hypot(dx, dy) > Math.max(w, h)) { map.jumpTo({ center: target.position, bearing: bearing + turn }); return }
      // The target already moves smoothly (interpolated), so lock onto it exactly; positional smoothing would only
      // add lag. jumpTo never restarts an animation, unlike easeTo/flyTo per frame. Zoom and pitch are untouched.
      map.jumpTo({ center: map.unproject([w / 2 + dx, h / 2 + dy]), bearing: bearing + turn })
    }

    const render = (now: number) => {
      raf = requestAnimationFrame(render)
      const moved = live.tick(now)
      const s = sceneRef.current
      const dt = Math.min(0.1, (now - lastNow) / 1000)
      lastNow = now
      // Replayed vehicle: position from the track, heading from a time window around it, smoothed so turns ease in
      // and stops (no measurable motion) keep the last heading instead of flickering.
      let headChanged = false
      const raw = s.replayTime !== null ? replayHead(s.paths, s.replayTime) : null
      if (raw) {
        const scrubbed = lastReplayTime === null || Math.abs(s.replayTime! - lastReplayTime) > 300
        if (raw.yaw !== null) yawSmooth = yawSmooth === null || scrubbed ? raw.yaw : yawSmooth + angleDelta(yawSmooth, raw.yaw) * (1 - Math.exp(-dt / 0.15))
        const yaw = yawSmooth ?? 0
        headChanged = !head || Math.abs(angleDelta(head.yaw, yaw)) > 0.02 || head.position !== raw.position
        head = { position: raw.position, yaw }
        lastReplayTime = s.replayTime
      } else {
        headChanged = head !== null
        head = null; yawSmooth = null; lastReplayTime = null
      }
      const liveIdx = s.selectedId !== null ? live.index.get(s.selectedId) : undefined
      const nextMode = s.replayTime !== null ? 'replay' : s.selectedId !== null && s.paths.length === 0 && liveIdx !== undefined ? 'live' : null
      target = head ?? (nextMode === 'live' ? { position: [live.positions[2 * liveIdx!], live.positions[2 * liveIdx! + 1]], yaw: live.angles[liveIdx!] } : null)
      const modeChanged = nextMode !== mode
      mode = nextMode
      const focus = s.focus !== lastScene?.focus ? s.focus : null
      if (mode === null) { if (modeChanged) setFollow(false) }
      else if (modeChanged || (mode === 'live' && focus)) { map.stop(); startFollow(true) }
      else if (lastScene && lastScene.replayRun !== s.replayRun) { map.stop(); startFollow(false) }
      if (focus?.lon != null && focus.lat != null && Number.isFinite(focus.lon) && Number.isFinite(focus.lat)) {
        // Event click: show where it happened rather than where the vehicle is now.
        const at: [number, number] = [focus.lon, focus.lat]
        setFollow(false); glide = null
        pulse = { position: at, until: now + 6000 }
        map.stop()
        map.flyTo({ center: at, offset: FOLLOW_OFFSET, zoom: Math.max(FOLLOW_ZOOM, Math.min(map.getZoom(), 16.5)), pitch: Math.max(map.getPitch(), 55), speed: 2.2, essential: true })
      }
      followCamera(now, dt)
      const pulseExpired = pulse !== null && now > pulse.until
      if (pulseExpired) pulse = null
      const zoom = map.getZoom()
      const city = zoom >= 9
      if (zoom >= 11 && !streetRequested) {
        streetRequested = true
        void import('@/lib/vehicleMeshes').then(module => { street = module }).catch(console.error)
      }
      const meshModule = zoom >= 11 ? street : undefined
      const meshes = meshModule?.VEHICLE_MESHES
      const metersPerPixel = meshes ? 40_075_017 * Math.cos(map.getCenter().lat * Math.PI / 180) / (512 * 2 ** zoom) : 0
      const vehiclesChanged = vehicles !== s.vehicles
      const sel = s.selectedId
      const replaying = s.replayTime !== null
      const markersChanged = lastVersion !== live.version || vehiclesChanged || lastScene?.selectedId !== sel
      if (moved) viewportDirty = true
      const refreshViewport = city && !replaying && (markersChanged || !atCityZoom ||
        lastScene?.replayTime != null || (viewportDirty && now - lastViewport >= VIEWPORT_INTERVAL_MS))
      const fuelChanged = liveEvents.fuel !== lastFuel
      const depotLabels = zoom >= DEPOT_LABEL_ZOOM
      if (!pulse && !pulseExpired && !moved && !headChanged && live.version === lastVersion && s === lastScene &&
        atCityZoom === city && metersPerPixel === lastMetersPerPixel && !refreshViewport && !fuelChanged &&
        depotLabels === lastDepotLabels) return
      if (vehiclesChanged) {
        vehicles = s.vehicles
        byId = new Map(vehicles?.map(v => [v.vehicle_id, v]))
      }
      const f = live.frame
      if (markersChanged) {
        markers = []
        for (let index = 0; f && index < f.n; index++) {
          const id = f.ids[index], vehicle = byId.get(id)
          if (id !== sel && !live.opacity[index]) continue
          markers.push({ index, id, type: shapeFor(vehicle?.vehicle_type), rego: vehicle?.rego })
        }
      }
      if (markersChanged || fuelChanged) {
        // Vehicles mid-refuel get a ring; "now" is the newest simulated reading so a lagging feed doesn't expire them.
        lastFuel = liveEvents.fuel
        let simNow = 0
        for (let k = 0; f && k < f.n; k++) if (f.ts[k] > simNow) simNow = f.ts[k]
        refuelMarkers = []
        for (const [id, e] of lastFuel) {
          const index = live.index.get(id)
          if (index === undefined || !isRefuelling(e, simNow || Date.now())) continue
          if (id !== sel && !live.opacity[index]) continue
          refuelMarkers.push({ index, id, type: shapeFor(byId.get(id)?.vehicle_type) })
        }
      }
      lastDepotLabels = depotLabels
      if (refreshViewport) {
        const canvas = map.getCanvas()
        const visible = cityVehicles(markers, live.positions, sel, canvas.clientWidth, canvas.clientHeight, p => map.project(p))
        for (const type of TYPES) {
          const group = visible.groups.get(type) ?? []
          if (!sameMarkers(groups[type], group)) groups[type] = group
        }
        if (!sameMarkers(labels, visible.labels)) labels = visible.labels
        lastViewport = now
        viewportDirty = false
      } else if (!city && (markersChanged || atCityZoom)) {
        labels = markers.filter(d => d.rego && d.id === sel)
      }
      if (!depotsLayer || lastScene?.depots !== s.depots) {
        depotsLayer = new ScatterplotLayer<Depot>({
          id: 'depots', data: s.depots, getPosition: d => [d.lon, d.lat],
          radiusUnits: 'pixels', getRadius: 6, getFillColor: [15, 23, 42, 235], stroked: true,
          getLineColor: [255, 250, 240], lineWidthUnits: 'pixels', getLineWidth: 2.5,
          parameters: { depthCompare: 'always' },
        })
      }
      if (!pathsLayer || lastScene?.paths !== s.paths) {
        pathsLayer = new PathLayer<ReplayPath>({
          id: 'day-paths', data: s.paths, getPath: p => p.path, widthUnits: 'pixels', getWidth: 3,
          getColor: [99, 102, 241, 90], capRounded: true, jointRounded: true,
        })
      }
      atCityZoom = city
      lastMetersPerPixel = metersPerPixel
      lastVersion = live.version
      lastScene = s
      const positions = live.positions
      const positionVersion = live.positionVersion
      const position = ({ index }: VehicleMarker, { target }: AccessorContext<VehicleMarker>) => {
        target[0] = positions[index * 2]; target[1] = positions[index * 2 + 1]; target[2] = 0
        return target as [number, number, number]
      }
      const orientation = ({ index }: VehicleMarker, { target }: AccessorContext<VehicleMarker>) => {
        target[0] = 0; target[1] = live.angles[index]; target[2] = 0
        return target as [number, number, number]
      }
      const color = ({ index, id }: VehicleMarker): [number, number, number, number] => {
        const [r, g, b] = s.statusColors[f?.state[index] ?? 2] ?? s.statusColors[2]
        return [r, g, b, id === sel ? 255 : live.opacity[index] * (sel === null ? 1 : 0.35)]
      }
      const colorTriggers = [lastVersion, sel, s.statusColors]
      const sizeScale = (type: VehicleShape) => {
        const pixels = type === 'truck' ? 45 : 32
        return Math.min(1100, Math.max(1, metersPerPixel * pixels / meshes![type].length))
      }
      const labelHeights = { van: 0, truck: 0, field_service: 0 }
      if (meshes) for (const type of TYPES) labelHeights[type] = meshes[type].height * sizeScale(type)
      const pick = ({ object }: { object?: VehicleMarker }) => { if (object && !object.replay) onSelectRef.current(object.id) }
      const selPos = sel !== null && !replaying ? live.position(sel) : null
      const selVehicle = sel !== null ? byId.get(sel) : undefined
      const ghost: VehicleMarker[] = head ? [{ index: -1, id: sel ?? -1, type: shapeFor(selVehicle?.vehicle_type), rego: selVehicle?.rego, replay: true }] : []
      const headPosition = (d: VehicleMarker, context: AccessorContext<VehicleMarker>) => d.replay && head ? head.position : position(d, context)
      const ghostYaw = head?.yaw ?? 0
      overlay.setProps({
        layers: [
          depotsLayer,
          new TextLayer<Depot>({
            id: 'depot-labels', data: s.depots, visible: depotLabels && !replaying, billboard: true,
            getPosition: d => [d.lon, d.lat], getText: d => depotLabel(d.name), getPixelOffset: [0, -12],
            getSize: 11, sizeUnits: 'pixels', getAlignmentBaseline: 'bottom', getColor: [15, 23, 42], fontWeight: 700,
            fontFamily: 'ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif', characterSet: 'auto',
            background: true, backgroundPadding: [6, 3, 6, 3], backgroundBorderRadius: 5,
            getBackgroundColor: [255, 250, 240, 235], getBorderColor: [15, 23, 42, 90], getBorderWidth: 1,
            parameters: { depthCompare: 'always', depthWriteEnabled: false },
          }),
          pathsLayer,
          ...(replaying ? [new TripsLayer<ReplayPath>({
            id: 'replay', data: s.paths, getPath: p => p.path, getTimestamps: p => p.timestamps,
            currentTime: s.replayTime ?? 0, trailLength: 1800, fadeTrail: true, widthUnits: 'pixels',
            getWidth: 5, getColor: [79, 70, 229], visible: replaying, capRounded: true, jointRounded: true,
          })] : []),
          ...(meshModule ? TYPES.map(type => new meshModule.VehicleMeshLayer<VehicleMarker>({
            id: `vehicles-${type}`, data: groups[type], mesh: meshModule.VEHICLE_MESHES[type].mesh, sizeScale: sizeScale(type),
            getPosition: position, getColor: color, getOrientation: orientation,
            material: { ambient: 0.55, diffuse: 0.75, shininess: 24, specularColor: [22, 22, 22] },
            parameters: { cullMode: 'back' }, pickable: true, autoHighlight: true, onClick: pick, visible: !replaying,
            updateTriggers: { getPosition: [lastVersion, positionVersion], getColor: colorTriggers, getOrientation: [lastVersion, positionVersion] },
          })) : [new ScatterplotLayer<VehicleMarker>({
            id: 'vehicle-dots', data: markers, getPosition: position, getFillColor: color,
            radiusUnits: 'pixels', getRadius: d => d.id === sel ? 6 : 4, billboard: true,
            stroked: true, lineWidthUnits: 'pixels', getLineWidth: 1, getLineColor: d => [25, 37, 50, color(d)[3]],
            pickable: true, autoHighlight: true, onClick: pick, visible: !replaying,
            updateTriggers: { getPosition: [lastVersion, positionVersion], getFillColor: colorTriggers, getLineColor: colorTriggers, getRadius: sel },
          })]),
          new ScatterplotLayer<VehicleMarker>({
            id: 'refuelling', data: refuelMarkers, getPosition: position, visible: !replaying,
            radiusUnits: 'pixels', getRadius: city ? 15 : 8, filled: true, stroked: true,
            getFillColor: [14, 165, 233, 40], getLineColor: [2, 132, 199, 235], lineWidthUnits: 'pixels', getLineWidth: 2.5,
            parameters: { depthCompare: 'always', depthWriteEnabled: false },
            updateTriggers: { getPosition: [lastVersion, positionVersion] },
          }),
          // The replayed vehicle itself, driving along the historical track.
          ...(head ? (meshModule
            ? [new meshModule.VehicleMeshLayer<VehicleMarker>({
              id: 'replay-vehicle-mesh', data: ghost, mesh: meshModule.VEHICLE_MESHES[ghost[0]?.type ?? 'van'].mesh, sizeScale: 1.25 * sizeScale(ghost[0]?.type ?? 'van'),
              getPosition: headPosition, getColor: [250, 248, 240], getOrientation: () => [0, ghostYaw, 0],
              material: { ambient: 0.55, diffuse: 0.75, shininess: 24, specularColor: [22, 22, 22] },
              parameters: { cullMode: 'back' }, updateTriggers: { getPosition: head?.position, getOrientation: ghostYaw },
            })]
            : [new ScatterplotLayer<VehicleMarker>({
              id: 'replay-vehicle-dot', data: ghost, getPosition: headPosition, getFillColor: [79, 70, 229],
              radiusUnits: 'pixels', getRadius: 6, stroked: true, lineWidthUnits: 'pixels', getLineWidth: 1.5, getLineColor: [255, 255, 255],
              updateTriggers: { getPosition: s.replayTime },
            })]) : []),
          new TextLayer<VehicleMarker>({
            id: 'vehicle-labels', data: replaying ? ghost : labels, billboard: true,
            getPosition: (d, context) => {
              const p = headPosition(d, context)
              const t = context.target
              t[0] = p[0]; t[1] = p[1]; t[2] = labelHeights[d.type] * (d.replay ? 1.25 : 1)
              return t as [number, number, number]
            },
            getText: d => d.rego ?? '', getPixelOffset: d => [0, d.id === sel ? -14 : -10], getSize: d => d.id === sel ? 12 : 10.5, sizeUnits: 'pixels',
            getAlignmentBaseline: 'bottom', getColor: [255, 255, 255], fontWeight: 600,
            fontFamily: 'ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif', characterSet: 'auto',
            background: true, backgroundPadding: [5, 2, 5, 2], backgroundBorderRadius: 4,
            getBackgroundColor: d => d.id === sel ? [79, 70, 229, 235] : [32, 36, 40, 215],
            parameters: { depthCompare: 'always', depthWriteEnabled: false },
            updateTriggers: { getPosition: [lastVersion, positionVersion, metersPerPixel, s.replayTime], getPixelOffset: sel, getSize: sel, getBackgroundColor: sel },
          }),
          new ScatterplotLayer<[number, number]>({
            id: 'event-pulse', data: pulse ? [pulse.position, pulse.position] : [], getPosition: p => p,
            radiusUnits: 'pixels', getRadius: (_, { index }) => 8 + 34 * ((now / 1400 + index / 2) % 1), filled: true, stroked: true,
            getFillColor: (_, { index }) => [244, 63, 94, 70 * (1 - ((now / 1400 + index / 2) % 1))],
            getLineColor: (_, { index }) => [244, 63, 94, 230 * (1 - ((now / 1400 + index / 2) % 1))],
            lineWidthUnits: 'pixels', getLineWidth: 2, parameters: { depthCompare: 'always' },
            updateTriggers: { getRadius: now, getFillColor: now, getLineColor: now },
          }),
          new ScatterplotLayer({
            id: 'event-pin', data: pulse ? [pulse.position] : [], getPosition: (p: [number, number]) => p,
            radiusUnits: 'pixels', getRadius: 5, getFillColor: [244, 63, 94], stroked: true,
            getLineColor: [255, 255, 255], lineWidthUnits: 'pixels', getLineWidth: 2, parameters: { depthCompare: 'always' },
          }),
          new ScatterplotLayer({
            id: 'focus', data: selPos ? [selPos] : head ? [head.position] : [], getPosition: (p: [number, number]) => p,
            radiusUnits: 'pixels', getRadius: 14, filled: false, stroked: true,
            getLineColor: [79, 70, 229], lineWidthUnits: 'pixels', getLineWidth: 3,
          }),
        ],
      })
    }
    raf = requestAnimationFrame(render)
    map.on('mousedown', e => { downPoint = e.point })
    map.on('click', e => {
      // The click that ends a pan is not a deselect.
      if (downPoint && Math.hypot(e.point.x - downPoint.x, e.point.y - downPoint.y) > 4) return
      const picked = overlay.pickObject({ x: e.point.x, y: e.point.y, radius: 6 })
      if (!picked) onSelectRef.current(null)
    })
    return () => {
      cancelAnimationFrame(raf)
      canvasEl.removeEventListener('pointerdown', hold)
      window.removeEventListener('pointerup', release)
      window.removeEventListener('pointercancel', release)
      if (import.meta.env.MODE === 'benchmark') Reflect.deleteProperty(window, '__dbg')
      map.remove()
    }
  }, [])

  useEffect(() => { setAppearanceRef.current(basemap, theme) }, [basemap, theme])

  useEffect(() => {
    const map = mapRef.current
    if (!map || fittedPaths.current === scene.paths) return
    fittedPaths.current = scene.paths
    if (scene.paths.length === 0) return
    try {
      const b = new maplibregl.LngLatBounds()
      scene.paths.forEach(p => p.path.forEach(pt => {
        if (Number.isFinite(pt[0]) && Number.isFinite(pt[1])) b.extend(pt)
      }))
      if (b.isEmpty() || !b.toArray().flat().every(Number.isFinite)) return
      map.fitBounds(b, { padding: { top: 60, bottom: 60, left: 360, right: 420 }, maxZoom: 14, pitch: map.getPitch(), bearing: map.getBearing(), duration: 800 })
    } catch (error) {
      console.warn('Unable to fit replay track bounds', error)
    }
  }, [scene.paths])

  return (
    <div className="absolute inset-0">
      <div ref={container} className="h-full w-full" />
      {basemap === 'map' && <div aria-hidden="true" className="fleet-map-vignette pointer-events-none absolute inset-0" style={{ color: MAP_THEMES[theme].haze }} />}
      {!following && (
        <Button size="sm" variant="outline" onClick={() => resumeRef.current()}
          className="absolute top-3 z-10 -translate-x-1/2 bg-card shadow-md" style={{ left: `calc(50% + ${FOLLOW_OFFSET[0]}px)` }}>
          <LocateFixed className="size-4" /> Re-center
        </Button>
      )}
    </div>
  )
}
