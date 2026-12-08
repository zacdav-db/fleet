import { Settings } from 'lucide-react'
import { useId } from 'react'
import { Button } from '@/components/ui/button'
import { MAP_THEMES, MAP_THEME_IDS, type MapThemeId } from '@/lib/fleetTheme'
import { STATES } from '@/lib/live'
import { PALETTES, PALETTE_IDS, cssColor, type PaletteChoice, type PaletteId } from '@/lib/palettes'

export function MapSettings({ theme, onThemeChange, palette, autoPalette, onPaletteChange }: {
  theme: MapThemeId; onThemeChange: (id: MapThemeId) => void
  palette: PaletteChoice; autoPalette: PaletteId; onPaletteChange: (id: PaletteChoice) => void
}) {
  const id = useId()
  return (
    <>
      <Button type="button" variant="outline" size="icon" aria-label="Settings" popoverTarget={id}
        className="size-[38px] rounded-xl border-stone-300/80 bg-[#fffaf0] shadow-sm">
        <Settings />
      </Button>
      <div id={id} popover="auto" className="fixed inset-auto right-3 top-14 m-0 max-h-[calc(100dvh-4.25rem)] w-64 space-y-3 overflow-auto rounded-xl border border-border bg-background p-3 text-foreground shadow-md">
        <fieldset className="space-y-1">
          <legend className="mb-1 px-2 text-sm font-semibold">Map theme</legend>
          {MAP_THEME_IDS.map(key => {
            const { name, land, water, grass, motorway } = MAP_THEMES[key]
            return (
              <label key={key} className="flex cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-sm hover:bg-accent">
                <input type="radio" name={id + '-theme'} value={key} checked={theme === key} onChange={() => onThemeChange(key)} className="accent-primary" />
                <span className="flex-1">{name}</span>
                <span aria-hidden="true" className="flex gap-1">
                  {[land, water, grass, motorway].map(color => <span key={color} className="size-2.5 rounded-full ring-1 ring-black/25" style={{ background: color }} />)}
                </span>
              </label>
            )
          })}
        </fieldset>
        <fieldset className="space-y-1">
          <legend className="mb-1 px-2 text-sm font-semibold">Vehicle colours</legend>
          {(['auto', ...PALETTE_IDS] as const).map(key => {
            const { colors, label } = PALETTES[key === 'auto' ? autoPalette : key]
            return (
              <label key={key} className="flex cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-sm hover:bg-accent">
                <input type="radio" name={id + '-vehicle'} value={key} checked={palette === key} onChange={() => onPaletteChange(key)} className="accent-primary" />
                <span className="flex-1">{key === 'auto' ? 'Auto' : label}</span>
                <span aria-hidden="true" className="flex gap-1">
                  {colors.map((color, i) => <span key={STATES[i]} title={STATES[i]} className="size-2.5 rounded-full ring-1 ring-black/25" style={{ background: cssColor(color) }} />)}
                </span>
              </label>
            )
          })}
        </fieldset>
      </div>
    </>
  )
}
