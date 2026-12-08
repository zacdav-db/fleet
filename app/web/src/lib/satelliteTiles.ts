import { addProtocol } from 'maplibre-gl'

const ROOT = 'https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery/MapServer'
const PROTOCOL = 'fleet-imagery'
export const TILE_SIZE = 256
export const MAX_ZOOM = 19
export const SATELLITE_TILES = `${PROTOCOL}://{z}/{y}/{x}`
const BLOCK = 4
const coverage = new Map<string, Promise<number[]>>()
const missing = new Set<string>()

async function available(z: number, y: number, x: number) {
  const top = y - y % BLOCK
  const left = x - x % BLOCK
  const size = Math.min(BLOCK, 2 ** z)
  const key = `${z}/${top}/${left}`
  let pending = coverage.get(key)
  if (!pending) {
    pending = fetch(`${ROOT}/tilemap/${key}/${size}/${size}?f=json`, { signal: AbortSignal.timeout(5000) })
      .then(async response => {
        if (!response.ok) throw new Error(`Imagery coverage: ${response.status}`)
        const result = await response.json()
        if (!result.valid || !Array.isArray(result.data) || result.data.length !== size * size) throw new Error('Invalid imagery coverage')
        return result.data as number[]
      })
      .catch(error => {
        coverage.delete(key)
        throw error
      })
    coverage.set(key, pending)
    if (coverage.size > 1024) coverage.delete(coverage.keys().next().value!)
  }
  return (await pending)[(y - top) * size + x - left] === 1
}

async function resolveTile(z: number, y: number, x: number, signal: AbortSignal) {
  for (let level = Math.min(z, MAX_ZOOM); level >= 0; level--) {
    signal.throwIfAborted()
    const scale = 2 ** (z - level)
    const row = Math.floor(y / scale), col = Math.floor(x / scale)
    const key = `${level}/${row}/${col}`
    if (!missing.has(key) && await available(level, row, col).catch(() => false)) {
      signal.throwIfAborted()
      const response = await fetch(`${ROOT}/tile/${key}?blankTile=false`, { signal, headers: { accept: 'image/webp,*/*' } })
      if (response.ok) return { blob: await response.blob(), scale }
      if (response.status !== 404) throw new Error(`Satellite tile: ${response.status}`)
      missing.add(key)
      if (missing.size > 1024) missing.delete(missing.values().next().value!)
    }
  }
  throw new Error('No satellite imagery available for this tile')
}

export async function warmSatelliteTile(z: number, y: number, x: number, signal: AbortSignal) {
  await resolveTile(z, y, x, signal)
}

addProtocol(PROTOCOL, async ({ url }, { signal }) => {
  const [z, y, x] = url.slice(PROTOCOL.length + 3).split('/').map(Number)
  const { blob, scale } = await resolveTile(z, y, x, signal)
  if (scale === 1) return { data: await createImageBitmap(blob) }
  const image = await createImageBitmap(blob)
  try {
    const size = image.width / scale
    const canvas = document.createElement('canvas')
    canvas.width = canvas.height = TILE_SIZE
    canvas.getContext('2d')!.drawImage(image, (x % scale) * size, (y % scale) * size, size, size, 0, 0, TILE_SIZE, TILE_SIZE)
    return { data: await createImageBitmap(canvas) }
  } finally {
    image.close()
  }
})
