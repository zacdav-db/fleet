import type maplibregl from 'maplibre-gl'
import type { PaletteId } from './palettes'

type MapTheme = {
  name: string; vehicles: PaletteId; land: string; residential: string; grass: string; wood: string; water: string
  motorway: string; major: string; casing: string; minor: string; building: string; rail: string; boundary: string
  label: string; halo: string; shield: string; shieldHalo: string; satelliteHalo: string; sky: string; haze: string; light: string
}

export const MAP_THEMES = {
  sand: {
    name: 'Sand', vehicles: 'contrast', land: '#e6c79c', residential: '#d9b383', grass: '#8aa64a', wood: '#6f8f3a', water: '#2f7f82',
    motorway: '#55595e', major: '#55595e', casing: '#3f4246', minor: '#8b8d8f', building: '#f1ece2', rail: '#7a6a58', boundary: '#9b7b55',
    label: '#ffffff', halo: '#2b2d30', shield: '#ffffff', shieldHalo: '#2b2d30', satelliteHalo: '#2b2d30', sky: '#f6ead6', haze: '#f3e6d0', light: '#fff6e8',
  },
  light: {
    name: 'Light', vehicles: 'contrast', land: '#f3f4f5', residential: '#e4e7eb', grass: '#d6e5d9', wood: '#c0d4c6', water: '#a2c9df',
    motorway: '#6c7988', major: '#8994a3', casing: '#687385', minor: '#a8b0ba', building: '#fafbfc', rail: '#88909c', boundary: '#8c97a5',
    label: '#192534', halo: '#ffffff', shield: '#1a2736', shieldHalo: '#ffffff', satelliteHalo: '#253448', sky: '#f8fafc', haze: '#e5ebf1', light: '#f6faff',
  },
  dark: {
    name: 'Dark', vehicles: 'neon', land: '#182230', residential: '#293747', grass: '#243f36', wood: '#2d4c40', water: '#0b1825',
    motorway: '#a0a9bc', major: '#73849d', casing: '#344258', minor: '#586a82', building: '#55677e', rail: '#6f7990', boundary: '#5e7289',
    label: '#eff5ff', halo: '#172130', shield: '#eff5ff', shieldHalo: '#253348', satelliteHalo: '#172130', sky: '#0d1523', haze: '#172838', light: '#dae8ff',
  },
  green: {
    name: 'Muted green', vehicles: 'contrast', land: '#b9cbb0', residential: '#c9d2bc', grass: '#9bb793', wood: '#749a77', water: '#6d9eaf',
    motorway: '#53636a', major: '#6e7d79', casing: '#465657', minor: '#879388', building: '#e1e7d7', rail: '#777e6d', boundary: '#607965',
    label: '#263b34', halo: '#eaf0e4', shield: '#244037', shieldHalo: '#eaf0e4', satelliteHalo: '#253c34', sky: '#e3ece4', haze: '#ccdcd2', light: '#f1f6e8',
  },
  mono: {
    name: 'Mono', vehicles: 'accessible', land: '#e3e3e3', residential: '#c9c9c9', grass: '#adadad', wood: '#969696', water: '#535353',
    motorway: '#202020', major: '#4b4b4b', casing: '#181818', minor: '#858585', building: '#f6f6f6', rail: '#676767', boundary: '#5a5a5a',
    label: '#151515', halo: '#ffffff', shield: '#151515', shieldHalo: '#ffffff', satelliteHalo: '#151515', sky: '#f3f3f3', haze: '#dadada', light: '#ffffff',
  },
} as const satisfies Record<string, MapTheme>

export type MapThemeId = keyof typeof MAP_THEMES
export const MAP_THEME_IDS = Object.keys(MAP_THEMES) as MapThemeId[]
const STORAGE_KEY = 'fleet-map-theme'

export function readMapTheme(): MapThemeId {
  try {
    const value = localStorage.getItem(STORAGE_KEY)
    return MAP_THEME_IDS.find(id => id === value) ?? 'sand'
  } catch {
    return 'sand'
  }
}

export function writeMapTheme(id: MapThemeId) {
  try { localStorage.setItem(STORAGE_KEY, id) } catch { /* Storage is optional. */ }
}

const layout = (map: maplibregl.Map, id: string, props: Record<string, unknown>) => {
  for (const [k, v] of Object.entries(props)) map.setLayoutProperty(id, k, v)
}

/** Road shields ("A1", "M31"…) repeat every 200 px in Positron, stamping long highways dozens of times. */
const isShield = (l: { id: string; type: string; layout?: Record<string, unknown> }) =>
  l.type === 'symbol' && (/shield/.test(l.id) || JSON.stringify(l.layout?.['text-field'] ?? '').includes('"ref"'))

const paint = (map: maplibregl.Map, id: string, props: Record<string, unknown>) => {
  if (!map.getLayer(id)) return
  for (const [k, v] of Object.entries(props)) map.setPaintProperty(id, k, v)
}

export function applyFleetTheme(map: maplibregl.Map, theme: MapThemeId, satellite: boolean, initialize = false) {
  const T = MAP_THEMES[theme]
  for (const l of map.getStyle().layers ?? []) {
    const id = l.id
    if (l.type === 'symbol') {
      const shield = isShield(l)
      if (initialize && shield) {
        layout(map, id, {
          'symbol-spacing': 1000, 'symbol-avoid-edges': true,
          'text-allow-overlap': false, 'icon-allow-overlap': false, 'text-padding': 12, 'icon-padding': 12,
        })
        map.setLayerZoomRange(id, Math.max(10, l.minzoom ?? 0), Math.min(14, l.maxzoom ?? 24))
      } else if (initialize && id.startsWith('highway-name')) layout(map, id, { 'symbol-spacing': 500, 'symbol-avoid-edges': true })
      paint(map, id, {
        'text-color': satellite ? '#ffffff' : shield ? T.shield : T.label,
        'text-halo-color': satellite ? T.satelliteHalo : shield ? T.shieldHalo : T.halo,
        'text-halo-width': 1.4,
        ...(shield ? { 'icon-opacity': satellite || theme === 'sand' ? 1 : 0.65 } : {}),
      })
    }
    else if (satellite) continue
    else if (initialize && l.type === 'raster') map.setLayoutProperty(id, 'visibility', 'none')
    else if (id === 'background') paint(map, id, { 'background-color': T.land })
    else if (id === 'water') paint(map, id, { 'fill-color': T.water, 'fill-opacity': 1 })
    else if (id === 'waterway') paint(map, id, { 'line-color': T.water })
    else if (id === 'park' || id === 'landcover_glacier' || id === 'landcover_ice_shelf') paint(map, id, { 'fill-color': T.grass, 'fill-opacity': 0.85 })
    else if (id === 'landcover_wood') paint(map, id, { 'fill-color': T.wood, 'fill-opacity': 0.55 })
    else if (id === 'landuse_residential') paint(map, id, { 'fill-color': T.residential, 'fill-opacity': 0.7 })
    else if (id.startsWith('aeroway')) l.type === 'line' ? paint(map, id, { 'line-color': T.motorway }) : paint(map, id, { 'fill-color': T.residential })
    else if (id === 'road_area_pier') paint(map, id, { 'fill-color': T.minor })
    else if (id === 'building' && initialize) map.setLayoutProperty(id, 'visibility', 'none')
    else if (id === 'fleet-buildings') paint(map, id, { 'fill-extrusion-color': T.building })
    else if (l.type === 'line' && id.startsWith('railway')) paint(map, id, { 'line-color': T.rail })
    else if (l.type === 'line' && id.includes('casing')) paint(map, id, { 'line-color': T.casing })
    else if (l.type === 'line' && id.includes('motorway')) paint(map, id, { 'line-color': T.motorway })
    else if (l.type === 'line' && id.includes('major')) paint(map, id, { 'line-color': T.major })
    else if (l.type === 'line' && (id.includes('minor') || id.includes('path') || id.includes('pier'))) paint(map, id, { 'line-color': T.minor })
    else if (l.type === 'line' && id.startsWith('boundary')) paint(map, id, { 'line-color': T.boundary, 'line-opacity': 0.6 })
  }
  if (satellite) return
  if (initialize && !map.getLayer('fleet-buildings')) {
    map.addLayer({
      id: 'fleet-buildings', type: 'fill-extrusion', source: 'openmaptiles', 'source-layer': 'building', minzoom: 13,
      paint: {
        'fill-extrusion-color': T.building,
        'fill-extrusion-height': ['number', ['coalesce', ['get', 'render_height'], 6], 6],
        'fill-extrusion-base': ['number', ['coalesce', ['get', 'render_min_height'], 0], 0],
        'fill-extrusion-opacity': ['interpolate', ['linear'], ['zoom'], 13, 0, 14, 0.95],
        'fill-extrusion-vertical-gradient': true,
      },
    }, map.getLayer('waterway_line_label') ? 'waterway_line_label' : undefined)
  }
  map.setLight({ anchor: 'viewport', color: T.light, intensity: 0.45, position: [1.3, 210, 35] })
  map.setSky({
    'sky-color': T.sky, 'horizon-color': T.haze, 'fog-color': T.haze,
    'sky-horizon-blend': 0.6, 'horizon-fog-blend': 0.7, 'fog-ground-blend': 0.75, 'atmosphere-blend': 0,
  })
}
