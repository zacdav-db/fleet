type Marker = { index: number; id: number; type: string; rego?: string }
type Point = { x: number; y: number }

const PAD = 80
const LABEL_WIDTH = 62
const LABEL_HEIGHT = 26

export function cityVehicles<T extends Marker>(
  markers: T[], positions: Float64Array, selectedId: number | null, width: number, height: number,
  project: (position: [number, number]) => Point,
) {
  const groups = new Map<T['type'], T[]>()
  const labels: T[] = []
  const occupied = new Map<string, Point>()

  const add = (marker: T, selected: boolean) => {
    const lon = positions[2 * marker.index], lat = positions[2 * marker.index + 1]
    const p = Number.isFinite(lon) && Number.isFinite(lat) && Math.abs(lat) <= 90 ? project([lon, lat]) : null
    const near = p && p.x >= -PAD && p.x <= width + PAD && p.y >= -PAD && p.y <= height + PAD
    if (!selected && !near) return
    const group = groups.get(marker.type)
    if (group) group.push(marker)
    else groups.set(marker.type, [marker])
    if (!marker.rego) return
    if (selected) labels.push(marker)
    if (!near) return
    const x = Math.floor(p.x / LABEL_WIDTH), y = Math.floor(p.y / LABEL_HEIGHT)
    for (let dx = -1; dx <= 1; dx++) {
      for (let dy = -1; dy <= 1; dy++) {
        const other = occupied.get(`${x + dx}:${y + dy}`)
        if (other && Math.abs(p.x - other.x) < LABEL_WIDTH && Math.abs(p.y - other.y) < LABEL_HEIGHT) return
      }
    }
    occupied.set(`${x}:${y}`, p)
    if (!selected) labels.push(marker)
  }

  const selected = selectedId === null ? undefined : markers.find(marker => marker.id === selectedId)
  if (selected) add(selected, true)
  for (const marker of markers) if (marker !== selected) add(marker, false)
  return { groups, labels }
}
