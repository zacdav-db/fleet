import { useQuery } from '@tanstack/react-query'
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { FleetMap, type MapFocus, type ReplayPath } from '@/components/FleetMap'
import { EventFeed } from '@/components/EventFeed'
import { FeedStatus } from '@/components/FeedStatus'
import { MapSettings } from '@/components/MapSettings'
import { Sidebar } from '@/components/Sidebar'
import { api, type Daily } from '@/lib/api'
import { readBasemap, writeBasemap, type Basemap } from '@/lib/basemap'
import { liveEvents, type LiveEvent } from '@/lib/events'
import { MAP_THEMES, readMapTheme, writeMapTheme, type MapThemeId } from '@/lib/fleetTheme'
import { live } from '@/lib/live'
import { PALETTES, readPalette, writePalette, type PaletteChoice } from '@/lib/palettes'

const VehiclePanel = lazy(() => import('@/components/VehiclePanel').then(module => ({ default: module.VehiclePanel })))

export default function App() {
  const fleet = useQuery({ queryKey: ['fleet'], queryFn: api.fleet, staleTime: Infinity, retry: true, retryDelay: 15000 })
  const [selectedId, setSelectedId] = useState<number | null>(null)
  const [day, setDay] = useState<Daily | null>(null)
  const [replay, setReplay] = useState<number | null>(null)
  const [replayRun, setReplayRun] = useState(0)
  const [paths, setPaths] = useState<ReplayPath[]>([])
  const [focus, setFocus] = useState<MapFocus | null>(null)
  const focusNonce = useRef(0)
  const [basemap, setBasemap] = useState(readBasemap)
  const [theme, setTheme] = useState(readMapTheme)
  const [palette, setPalette] = useState(readPalette)

  const showBasemap = (next: Basemap) => {
    setBasemap(next)
    writeBasemap(next)
  }
  const changeTheme = (next: MapThemeId) => { setTheme(next); writeMapTheme(next) }
  const changePalette = (next: PaletteChoice) => { setPalette(next); writePalette(next) }

  useEffect(() => { live.connect(); liveEvents.connect(); return () => { live.close(); liveEvents.close() } }, [])
  const select = useCallback((id: number | null) => {
    setSelectedId(id); setDay(null); setReplay(null); setPaths([])
    setFocus(id === null ? null : { id, nonce: ++focusNonce.current })
  }, [])
  /** Event feed click: open the vehicle, but fly to where the event happened and pulse it. */
  const focusEvent = useCallback((e: LiveEvent) => {
    select(e.vehicle_id)
    setFocus({ id: e.vehicle_id, lon: e.lon, lat: e.lat, nonce: ++focusNonce.current })
  }, [select])
  const onFilter = useCallback((ids: Set<number> | null) => live.setVisible(ids), [])
  const restartFollow = useCallback(() => setReplayRun(run => run + 1), [])
  const vehicle = fleet.data?.vehicles.find(v => v.vehicle_id === selectedId)
  const replayTime = day ? replay : null
  const autoPalette = MAP_THEMES[theme].vehicles
  const statusColors = PALETTES[palette === 'auto' ? autoPalette : palette].colors
  const scene = useMemo(() => ({ selectedId, paths: day ? paths : [], replayTime, replayRun, focus, depots: fleet.data?.depots ?? [], vehicles: fleet.data?.vehicles, statusColors }),
    [selectedId, day, paths, replayTime, replayRun, focus, fleet.data, statusColors])
  // Replay time ticks every animation frame; keep the sidebar and event feed out of those re-renders.
  const sidebar = useMemo(() => fleet.data && <Sidebar vehicles={fleet.data.vehicles} selectedId={selectedId} onSelect={select} onFilter={onFilter} statusColors={statusColors} />, [fleet.data, selectedId, select, onFilter, statusColors])
  const feed = useMemo(() => fleet.data && <EventFeed vehicles={fleet.data.vehicles} onSelect={select} onFocus={focusEvent} />, [fleet.data, select, focusEvent])

  return (
    <div className="relative h-full w-full overflow-hidden">
      <FleetMap scene={scene} onSelect={select} basemap={basemap} theme={theme} />
      {sidebar}
      {feed}
      {vehicle && (
        <Suspense fallback={null}>
          <VehiclePanel key={vehicle.vehicle_id} vehicle={vehicle} onClose={() => select(null)} reserveAttributionSpace={basemap === 'satellite'} statusColors={statusColors}
            day={day} onDay={d => { if (day?.local_date !== d?.local_date) setPaths([]); setDay(d) }} replay={replay} onReplay={setReplay} onReplayStart={restartFollow} onPaths={setPaths} />
        </Suspense>
      )}
      <FeedStatus />
      {fleet.isLoading && <div className="absolute left-1/2 top-4 -translate-x-1/2 rounded-xl bg-card px-3 py-1.5 text-sm shadow">
        {fleet.failureReason?.message.startsWith('503') ? 'No fleet data yet: run the fleet-generate job. Retrying…' : 'Loading fleet…'}
      </div>}
      <div className="absolute right-3 top-3 z-20 flex items-center gap-1.5">
        <div role="group" aria-label="Map view" className="fleet-view-switch flex rounded-xl border border-stone-300/80 bg-[#fffaf0] p-1 text-xs font-semibold shadow-sm">
          <button type="button" aria-pressed={basemap === 'map'} onClick={() => showBasemap('map')}>Map</button>
          <button type="button" aria-pressed={basemap === 'satellite'} onClick={() => showBasemap('satellite')}>Satellite</button>
        </div>
        <MapSettings theme={theme} onThemeChange={changeTheme} palette={palette} autoPalette={autoPalette} onPaletteChange={changePalette} />
      </div>
    </div>
  )
}
