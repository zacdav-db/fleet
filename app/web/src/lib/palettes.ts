type RGB = readonly [number, number, number]
export type StateColors = readonly [RGB, RGB, RGB]

export const PALETTES = {
  current: { label: 'Current', colors: [[22, 214, 120], [255, 184, 0], [248, 247, 242]] },
  contrast: { label: 'High contrast', colors: [[23, 91, 237], [216, 75, 0], [200, 0, 122]] },
  accessible: { label: 'Colour-blind safe', colors: [[0, 114, 178], [230, 159, 0], [204, 121, 167]] },
  neon: { label: 'Neon', colors: [[54, 248, 250], [215, 255, 53], [255, 79, 198]] },
} as const satisfies Record<string, { label: string; colors: StateColors }>
export type PaletteId = keyof typeof PALETTES
export type PaletteChoice = PaletteId | 'auto'
export const PALETTE_IDS = Object.keys(PALETTES) as PaletteId[]
export const cssColor = (color: RGB) => `rgb(${color.join(', ')})`

const STORAGE_KEY = 'fleet-vehicle-palette'
export function readPalette(): PaletteChoice {
  try {
    const value = localStorage.getItem(STORAGE_KEY)
    return PALETTE_IDS.find(id => id === value) ?? 'auto'
  } catch {
    return 'auto'
  }
}

export function writePalette(id: PaletteChoice) {
  try { localStorage.setItem(STORAGE_KEY, id) } catch { /* Storage is optional. */ }
}
