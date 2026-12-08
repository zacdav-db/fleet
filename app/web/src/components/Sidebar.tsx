import { useVirtualizer } from '@tanstack/react-virtual'
import { Fuel, Search } from 'lucide-react'
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { Badge } from '@/components/ui/badge'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import type { Vehicle } from '@/lib/api'
import { isRefuelling, useFuelEvents, useLiveEvents } from '@/lib/events'
import { live, STATES } from '@/lib/live'
import { cssColor, type StateColors } from '@/lib/palettes'
import { cn } from '@/lib/utils'

const TYPE_LABEL: Record<string, string> = { van: 'Van', truck: 'Truck', field_service: 'Field service' }
const SORTS = { relevance: 'Relevant', rego: 'Rego', fuel: 'Low fuel' } as const
type Sort = keyof typeof SORTS
const RECENT_MS = 15 * 60 * 1000
const SEGMENTS = 'grid gap-0.5 rounded-lg border border-border bg-muted/70 p-0.5'
const SEGMENT = 'min-w-0 cursor-pointer truncate rounded-lg px-1 text-[11px] font-medium transition-colors'
const fuelLevel = (pct: number | undefined) => pct !== undefined && Number.isFinite(pct) ? Math.max(0, Math.min(100, pct)) : undefined

export function Sidebar({ vehicles, selectedId, onSelect, onFilter, statusColors }: {
  vehicles: Vehicle[]; selectedId: number | null; onSelect: (id: number) => void; onFilter: (ids: Set<number> | null) => void
  statusColors: StateColors
}) {
  useSyncExternalStore(live.subscribe, live.getVersion)
  const [q, setQ] = useState('')
  const [type, setType] = useState<string | null>(null)
  const [state, setState] = useState<number | null>(null)
  const [sort, setSort] = useState<Sort>('relevance')
  const events = useLiveEvents()
  const fuelEvents = useFuelEvents()
  const f = live.frame
  let simNow = 0
  if (f) for (let k = 0; k < f.n; k++) if (f.ts[k] > simNow) simNow = f.ts[k]

  const counts = [0, 0, 0]
  if (f) for (let i = 0; i < f.n; i++) counts[f.state[i]]++

  const filtered = useMemo(() => {
    const needle = q.trim().toLowerCase()
    const list = vehicles.filter(v => {
      if (type && v.vehicle_type !== type) return false
      if (state !== null) {
        const i = live.index.get(v.vehicle_id)
        if (i === undefined || live.frame?.state[i] !== state) return false
      }
      if (!needle) return true
      return [v.rego, v.make, v.model, v.depot, v.driver ?? '', v.state].some(s => s.toLowerCase().includes(needle))
    })
    return list
  }, [vehicles, q, type, state, state !== null ? live.version : 0])
  const filterAll = !q.trim() && !type && state === null
  useEffect(() => onFilter(filterAll ? null : new Set(filtered.map(v => v.vehicle_id))), [filtered, filterAll, onFilter])

  // Re-rank at most every 5 s (one live frame) so rows don't jitter on every tween.
  const recent = useMemo(() => {
    const m = new Map<number, number>()
    const newest = events[0]?.ts_ms ?? 0
    for (const e of events) if (newest - e.ts_ms < RECENT_MS) m.set(e.vehicle_id, (m.get(e.vehicle_id) ?? 0) + 1)
    return m
  }, [events])
  // Freeze live sort orders while the pointer is over the list so rows don't re-rank under the cursor
  // (a click landing just after a live frame used to select whichever vehicle had moved into that row).
  const [hovering, setHovering] = useState(false)
  const frozen = useRef<{ sort: Sort; rows: Vehicle[] } | null>(null)
  const sorted = useMemo(() => {
    if (sort === 'rego') return [...filtered].sort((a, b) => a.rego.localeCompare(b.rego))
    if (hovering && frozen.current?.sort === sort) {
      const keep = new Set(filtered)
      const prev = frozen.current.rows.filter(v => keep.has(v))
      if (prev.length === filtered.length) return prev
    }
    const fr = live.frame
    const key = (v: Vehicle) => {
      const i = live.index.get(v.vehicle_id)
      if (sort === 'fuel') return fuelLevel(i === undefined ? undefined : fr?.fuel[i]) ?? 101
      const st = i !== undefined && fr ? fr.state[i] : 2
      const spd = i !== undefined && fr ? fr.speed[i] : 0
      return (recent.get(v.vehicle_id) ? 0 : 1e6) + st * 1e4 - spd
    }
    return filtered.map(v => [key(v), v] as const).sort((a, b) => a[0] - b[0] || (sort === 'fuel' ? a[1].rego.localeCompare(b[1].rego) : 0)).map(x => x[1])
  }, [filtered, sort, recent, live.version, hovering])
  frozen.current = { sort, rows: sorted }

  const parent = useRef<HTMLDivElement>(null)
  const rows = useVirtualizer({ count: sorted.length, getScrollElement: () => parent.current, estimateSize: () => 58, overscan: 8, paddingStart: 6, paddingEnd: 6 })

  return (
    <Card className="absolute left-3 top-3 bottom-3 z-10 flex w-80 flex-col overflow-hidden">
      <div className="mx-4 grid grid-cols-3 gap-1 border-b border-border/70 pt-3 pb-3">
        {STATES.map((s, i) => (
          <button key={s} onClick={() => setState(state === i ? null : i)} aria-pressed={state === i}
            className={cn('flex cursor-pointer flex-col items-center rounded-lg py-1.5 text-center transition-colors hover:bg-accent', state === i && 'bg-accent ring-1 ring-inset ring-primary/30')}>
            <span className="text-lg leading-6 font-semibold tabular-nums">{counts[i]}</span>
            <span className="text-[11px] capitalize text-muted-foreground">{s}</span>
            <span aria-hidden="true" className="mt-1 h-0.5 w-5 rounded-full ring-1 ring-black/10" style={{ backgroundColor: cssColor(statusColors[i]) }} />
          </button>
        ))}
      </div>
      <div className="space-y-2.5 px-4 pt-3 pb-3">
        <div className="relative">
          <Search className="absolute left-2.5 top-2.5 size-4 text-muted-foreground" />
          <Input aria-label="Search vehicles" className="pl-8" placeholder="Rego, driver, depot…" value={q} onChange={e => setQ(e.target.value)} />
        </div>
        <div role="group" aria-label="Vehicle type" className={cn(SEGMENTS, 'h-9 w-full grid-cols-4')}>
          {[null, 'van', 'truck', 'field_service'].map(t => (
            <button key={t ?? 'all'} onClick={() => setType(t)} aria-pressed={type === t} aria-label={t ? TYPE_LABEL[t] : 'All'}
              className={cn(SEGMENT, type === t ? 'bg-primary text-primary-foreground' : 'text-foreground hover:bg-accent')}>
              {t === 'field_service' ? 'Field' : t ? TYPE_LABEL[t] : 'All'}
            </button>
          ))}
        </div>
        <div className="flex items-center justify-between gap-2 text-xs text-muted-foreground">
          <span className="pl-0.5 tabular-nums">{filtered.length} {filtered.length === 1 ? 'vehicle' : 'vehicles'}</span>
          <div role="group" aria-label="Sort vehicles" className={cn(SEGMENTS, 'h-7 grid-flow-col')}>
            {(Object.keys(SORTS) as Sort[]).map(key => (
              <button key={key} onClick={() => { if (sort !== key) { setSort(key); parent.current?.scrollTo({ top: 0 }) } }} aria-pressed={sort === key}
                className={cn(SEGMENT, 'px-2', sort === key ? 'bg-primary text-primary-foreground' : 'text-foreground hover:bg-accent')}>
                {SORTS[key]}
              </button>
            ))}
          </div>
        </div>
      </div>
      <div ref={parent} className="thin-scroll flex-1 overflow-auto border-t border-border" onPointerEnter={() => setHovering(true)} onPointerLeave={() => setHovering(false)}>
        <div style={{ height: rows.getTotalSize(), position: 'relative' }}>
          {rows.getVirtualItems().map(r => {
            const v = sorted[r.index]
            const i = live.index.get(v.vehicle_id)
            const st = i !== undefined && f ? f.state[i] : 2
            const spd = i !== undefined && f ? f.speed[i] : 0
            const fuel = fuelLevel(i === undefined ? undefined : f?.fuel[i])
            const fuelText = fuel === undefined ? 'Fuel unavailable' : `Fuel ${Math.round(fuel)}%`
            const fuelEvent = fuelEvents.get(v.vehicle_id)
            const refuelling = simNow > 0 && isRefuelling(fuelEvent, simNow)
            return (
              <button key={v.vehicle_id} onClick={() => onSelect(v.vehicle_id)}
                style={{ position: 'absolute', top: 0, left: 8, right: 8, height: r.size, transform: `translateY(${r.start}px)` }}
                className={cn('flex cursor-pointer items-center gap-3 rounded-lg px-2.5 text-left transition-colors hover:bg-accent', selectedId === v.vehicle_id && 'bg-accent ring-1 ring-inset ring-primary/20')}>
                <span title={STATES[st]} className="size-2.5 shrink-0 rounded-full ring-1 ring-black/25" style={{ backgroundColor: cssColor(statusColors[st]) }} />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2 text-sm leading-5 font-medium">{v.rego}
                    <Badge className="px-1 py-0 text-[10px] leading-4 font-normal text-muted-foreground">{TYPE_LABEL[v.vehicle_type] ?? v.vehicle_type}</Badge>
                  </div>
                  <div className="truncate text-xs text-muted-foreground">{v.make} {v.model} · {v.depot}</div>
                  <div className="mt-0.5 flex items-center gap-1.5">
                    <span title={fuelText} role={fuel === undefined ? undefined : 'meter'} aria-label={fuel === undefined ? undefined : 'Fuel'}
                      aria-valuemin={0} aria-valuemax={100} aria-valuenow={fuel} className="h-1 min-w-0 flex-1 overflow-hidden rounded-full bg-muted ring-1 ring-inset ring-black/10">
                      {fuel !== undefined && <span className={cn('block h-full rounded-full', fuel < 15 ? 'bg-red-600' : fuel < 35 ? 'bg-amber-500' : 'bg-primary/65')}
                        style={{ width: `${fuel}%` }} />}
                    </span>
                    <span className="w-8 text-right text-[10px] leading-3 tabular-nums text-muted-foreground" title={fuelText}>
                      {fuel === undefined ? '—' : `${Math.round(fuel)}%`}
                    </span>
                  </div>
                </div>
                <div className="shrink-0 text-right text-xs tabular-nums text-muted-foreground">
                  {refuelling
                    ? <span title={fuelEvent?.fuel_station_name ? `Refuelling at ${fuelEvent.fuel_station_name}` : 'Refuelling'}
                      className="inline-flex items-center gap-1 rounded-full bg-sky-100 px-1.5 py-0.5 text-[10px] font-medium text-sky-800 ring-1 ring-inset ring-sky-300/70">
                      <Fuel className="size-3" />Refuelling</span>
                    : st === 0 ? `${Math.round(spd)} km/h` : STATES[st]}
                </div>
              </button>
            )
          })}
        </div>
      </div>
    </Card>
  )
}
