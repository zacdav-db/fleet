import type maplibregl from 'maplibre-gl'
import { MAX_ZOOM, SATELLITE_TILES, TILE_SIZE, warmSatelliteTile } from './satelliteTiles'

export type Basemap = 'map' | 'satellite'

const IMAGERY = 'esri-world-imagery'
const STORAGE_KEY = 'fleet-basemap'

export function readBasemap(): Basemap {
  try {
    const stored = localStorage.getItem(STORAGE_KEY)
    if (stored === 'satellite') return 'satellite'
    if (stored === 'tiny') writeBasemap('map')
  } catch {
    // The toggle still works when browser storage is unavailable.
  }
  return 'map'
}

export function writeBasemap(basemap: Basemap) {
  try {
    localStorage.setItem(STORAGE_KEY, basemap)
  } catch {
    // Keep the in-memory choice when browser storage is unavailable.
  }
}

function satellitePrefetch(map: maplibregl.Map) {
  const warmed = new Set<string>()
  let controller: AbortController | undefined
  let pending = new Set<string>()
  let running = 0

  const pump = () => {
    const signal = controller?.signal
    if (!signal) return
    for (const url of pending) {
      if (running >= 4) break
      pending.delete(url)
      if (warmed.has(url)) continue
      warmed.add(url)
      if (warmed.size > 384) warmed.delete(warmed.values().next().value!)
      running++
      const [z, y, x] = url.split('/').map(Number)
      void warmSatelliteTile(z, y, x, signal)
        .catch(() => { warmed.delete(url) })
        .finally(() => { running--; pump() })
    }
  }

  const prefetch = () => {
    if (!controller || map.isMoving() || !map.areTilesLoaded()) return
    const visible = new Set<string>()
    const neighbors = new Set<string>()
    for (const { canonical: { z, x, y } } of map.coveringTiles({ tileSize: TILE_SIZE, maxzoom: MAX_ZOOM, roundZoom: true })) {
      const width = 2 ** z
      visible.add(`${z}/${y}/${x}`)
      for (let dy = -1; dy <= 1; dy++) for (let dx = -1; dx <= 1; dx++) {
        if ((!dx && !dy) || y + dy < 0 || y + dy >= width) continue
        const wrappedX = (x + dx + width) % width
        neighbors.add(`${z}/${y + dy}/${wrappedX}`)
      }
    }
    pending = new Set([...neighbors].filter(url => !visible.has(url) && !warmed.has(url)))
    pump()
  }

  const stop = () => {
    controller?.abort()
    controller = undefined
    pending.clear()
  }
  map.on('idle', prefetch)
  map.on('movestart', () => { pending.clear() })
  map.on('remove', stop)
  return (on: boolean) => {
    if (on) controller = new AbortController()
    else stop()
  }
}

export function configureFleetBasemap(map: maplibregl.Map): (basemap: Basemap) => void {
  const layers = map.getStyle().layers
  const firstLabel = layers.find(layer => layer.type === 'symbol')?.id
  const scenery = layers.filter(layer => layer.type !== 'background' && layer.type !== 'symbol')
    .map(layer => ({ id: layer.id, visibility: map.getLayoutProperty(layer.id, 'visibility') ?? 'visible' }))
  const prefetch = satellitePrefetch(map)
  let current: Basemap = 'map'

  return basemap => {
    if (current === basemap) return
    const satellite = basemap === 'satellite'
    if (satellite && !map.getSource(IMAGERY)) {
      map.addSource(IMAGERY, {
        type: 'raster',
        tiles: [SATELLITE_TILES],
        tileSize: TILE_SIZE,
        maxzoom: MAX_ZOOM,
        attribution: 'Esri, Maxar, Earthstar Geographics',
      })
      map.addLayer({ id: IMAGERY, source: IMAGERY, type: 'raster', paint: { 'raster-fade-duration': 0 } }, firstLabel)
    }
    map.setLayoutProperty(IMAGERY, 'visibility', satellite ? 'visible' : 'none')
    for (const { id, visibility } of scenery) map.setLayoutProperty(id, 'visibility', satellite ? 'none' : visibility)
    if (satellite) map.setSky({
      'sky-color': '#18252d', 'horizon-color': '#18252d', 'fog-color': '#18252d',
      'fog-ground-blend': 1, 'atmosphere-blend': 0,
    })
    prefetch(satellite)
    current = basemap
  }
}
