import { useQuery } from '@tanstack/react-query'
import { Fuel, MapPin, Pause, Play, UserRound, X } from 'lucide-react'
import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { api, ts, type Daily, type Vehicle } from '@/lib/api'
import { EVENT_TONE, eventDetail, eventLabel, isRefuelling, useFuelEvents } from '@/lib/events'
import { live, STATES } from '@/lib/live'
import { cssColor, type StateColors } from '@/lib/palettes'
import { cn, fmtNum, fmtTime } from '@/lib/utils'

const SPEEDS = [60, 300, 1200]
const RANGES = [{ days: 30, label: '30d' }, { days: 90, label: '3m' }, { days: 366, label: '12m' }]
const TYPE_LABEL: Record<string, string> = { van: 'Van', truck: 'Truck', field_service: 'Field service' }

const ago = (ms: number, now: number) => {
  const s = Math.max(0, Math.round((now - ms) / 1000))
  return s < 10 ? 'just now' : s < 90 ? `${s}s ago` : s < 5400 ? `${Math.round(s / 60)}m ago` : `${Math.round(s / 3600)}h ago`
}
const fmtDate = (ms: number, opts: Intl.DateTimeFormatOptions = { day: 'numeric', month: 'short', year: 'numeric' }) =>
  new Date(ms).toLocaleDateString('en-GB', opts)
const fmtClock = (ms: number, tz: string, sec = false) =>
  new Date(ms).toLocaleTimeString('en-AU', { timeZone: tz, hour: 'numeric', minute: '2-digit', second: sec ? '2-digit' : undefined })
const fmtDay = (d: string) => fmtDate(Date.parse(d + 'T00:00:00'), { weekday: 'short', day: 'numeric', month: 'short', year: 'numeric' })

const SEGMENTS = 'inline-grid grid-flow-col gap-0.5 rounded-lg border border-border bg-muted/70 p-0.5'
const SEGMENT = 'cursor-pointer rounded-lg px-2 py-0.5 text-[11px] font-medium transition-colors'

function FuelBar({ pct, litres }: { pct: number; litres: number }) {
  const color = pct < 15 ? 'bg-red-500' : pct < 35 ? 'bg-amber-500' : 'bg-emerald-500'
  return (
    <div className="min-w-0 flex-1" aria-label={`Fuel ${Math.round(pct)}%`}>
      <div className="mb-1.5 flex items-baseline justify-between gap-2 text-xs">
        <span className="flex items-center gap-1 text-muted-foreground"><Fuel className="size-3" />Fuel</span>
        <span className="tabular-nums"><span className="font-medium">{Math.round(pct)}%</span><span className="text-muted-foreground"> · {fmtNum(litres)} L</span></span>
      </div>
      <div className="h-2 overflow-hidden rounded-full bg-muted ring-1 ring-inset ring-black/5">
        <div className={cn('h-full rounded-full transition-[width] duration-700', color)} style={{ width: `${Math.max(0, Math.min(100, pct))}%` }} />
      </div>
    </div>
  )
}

function Stat({ label, value, unit }: { label: string; value: string; unit?: string }) {
  return (
    <div className="min-w-0">
      <dt className="text-[11px] text-muted-foreground">{label}</dt>
      <dd className="text-sm font-semibold tabular-nums">{value}{unit && <span className="ml-0.5 text-xs font-normal text-muted-foreground">{unit}</span>}</dd>
    </div>
  )
}

function SectionTitle({ children, aside }: { children: ReactNode; aside?: React.ReactNode }) {
  return (
    <div className="flex min-h-7 items-center justify-between gap-2">
      <h3 className="text-sm font-semibold tracking-tight">{children}</h3>
      {aside}
    </div>
  )
}

function YearChart({ days, selected, onPick }: { days: Daily[]; selected: string | null; onPick: (d: Daily) => void }) {
  const max = Math.max(1, ...days.map(d => d.km))
  const w = 348, h = 80, bw = w / Math.max(days.length, 1)
  const [hover, setHover] = useState<Daily | null>(null)
  const shown = hover
  return (
    <div>
      <svg viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none" className="block h-20 w-full cursor-pointer overflow-hidden rounded-lg" onMouseLeave={() => setHover(null)}>
        {days.map((d, i) => {
          const bh = Math.max(1, (d.km / max) * (h - 4))
          const sel = d.local_date === selected
          return (
            <rect key={d.local_date} x={i * bw} y={h - bh} width={Math.max(bw - 0.3, 0.6)} height={bh}
              className={sel ? 'fill-neutral-900' : d.km > 0 ? 'fill-stone-400/80 hover:fill-stone-700' : 'fill-stone-200'}
              onMouseEnter={() => setHover(d)} onClick={() => onPick(d)} />
          )
        })}
      </svg>
      <div className="relative mt-0.5 h-3 text-[10px] text-muted-foreground">
        {days.map((d, i) => d.local_date.endsWith('-01') && (
          <span key={d.local_date} className={cn('absolute', (i + 0.5) / days.length > 0.96 ? '-translate-x-full' : (i + 0.5) / days.length < 0.04 ? '' : '-translate-x-1/2')} style={{ left: `${((i + 0.5) / days.length) * 100}%` }}>
            {new Date(d.local_date + 'T00:00:00').toLocaleDateString('en-GB', { month: 'short' })}
          </span>
        ))}
      </div>
      <div className="mt-1.5 h-4 truncate text-xs text-muted-foreground tabular-nums">
        {shown ? <><span className="font-medium text-foreground">{fmtDay(shown.local_date)}</span> · {fmtNum(shown.km)} km · {fmtNum(shown.drive_hours, 1)} h · {shown.event_count} events</> : selected ? 'Hover to preview another day' : 'Click a day to replay it'}
      </div>
    </div>
  )
}

export function VehiclePanel({ vehicle, onClose, reserveAttributionSpace, statusColors, day, onDay, replay, onReplay, onReplayStart, onPaths }: {
  vehicle: Vehicle; onClose: () => void
  reserveAttributionSpace: boolean
  statusColors: StateColors
  day: Daily | null; onDay: (d: Daily | null) => void
  replay: number | null; onReplay: (t: number | null) => void
  onReplayStart: () => void
  onPaths: (p: { path: [number, number][]; timestamps: number[]; tripId: number }[]) => void
}) {
  useSyncExternalStore(live.subscribe, live.getVersion)
  const id = vehicle.vehicle_id
  const daily = useQuery({ queryKey: ['daily', id], queryFn: () => api.daily(id), staleTime: 300_000 })
  const maint = useQuery({ queryKey: ['maint', id], queryFn: () => api.maintenance(id), staleTime: 300_000 })
  const from = day ? ts(day.first_ts) : 0
  const to = day ? ts(day.last_ts) + 1000 : 0
  const trips = useQuery({ queryKey: ['trips', id, from, to], queryFn: () => api.trips(id, from, to), enabled: !!day, staleTime: Infinity })
  const events = useQuery({ queryKey: ['events', id, from, to], queryFn: () => api.events(id, from, to), enabled: !!day, staleTime: Infinity })

  // Drop degenerate trips (empty/one-point polylines or timestamp/point count mismatches): an all-empty set made the
  // map's fitBounds throw on empty bounds and blank the whole app; mismatches make the replay head read undefined points.
  const paths = useMemo(() => (trips.data ?? []).flatMap(t => {
    if (!t.polyline || !t.point_ts_ms) return []
    const path = decodePolyline6(t.polyline)
    if (path.length < 2 || path.length !== t.point_ts_ms.length || path.some(p => !Number.isFinite(p[0]) || !Number.isFinite(p[1]))) return []
    return [{ tripId: t.trip_id, path, timestamps: t.point_ts_ms.map(v => (v - from) / 1000) }]
  }).sort((a, b) => a.timestamps[0] - b.timestamps[0]), [trips.data, from])
  useEffect(() => { onPaths(paths) }, [paths, onPaths])

  const span = paths.length ? [paths[0].timestamps[0], paths[paths.length - 1].timestamps.at(-1)!] : null
  const [playing, setPlaying] = useState(false)
  const [mult, setMult] = useState(300)
  const replayRef = useRef(replay)
  replayRef.current = replay
  useEffect(() => {
    if (!playing || !span) return
    let raf = 0, last = performance.now()
    const step = (now: number) => {
      const t = Math.min(span[1], (replayRef.current ?? span[0]) + ((now - last) / 1000) * mult)
      last = now
      onReplay(t)
      if (t >= span[1]) setPlaying(false); else raf = requestAnimationFrame(step)
    }
    raf = requestAnimationFrame(step)
    return () => cancelAnimationFrame(raf)
  }, [playing, mult, span?.[0], span?.[1]])

  const i = live.index.get(id)
  const f = live.frame
  const st = i !== undefined && f ? f.state[i] : null
  const [range, setRange] = useState(90)
  const [showAll, setShowAll] = useState(false)
  useEffect(() => setShowAll(false), [day?.local_date])
  const shownDays = useMemo(() => (daily.data ?? []).slice(-range), [daily.data, range])
  const totals = useMemo(() => shownDays.reduce((a, d) => ({ km: a.km + d.km, h: a.h + d.drive_hours, ev: a.ev + d.event_count, fuel: a.fuel + d.fuel_used_l }), { km: 0, h: 0, ev: 0, fuel: 0 }), [shownDays])
  const tz = vehicle.timezone

  let simNow = 0
  if (f) for (let k = 0; k < f.n; k++) if (f.ts[k] > simNow) simNow = f.ts[k]
  const fuelEvent = useFuelEvents().get(id)
  const refuelling = simNow > 0 && isRefuelling(fuelEvent, simNow)
  const stopReplay = () => { onReplay(null); setPlaying(false) }

  return (
    <Card className={cn('absolute right-3 top-14 z-10 flex w-[380px] flex-col overflow-hidden', reserveAttributionSpace ? 'bottom-10' : 'bottom-3')}>
      <header className="px-4 pt-4 pb-3">
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2">
            <h2 className="truncate text-xl leading-7 font-semibold tracking-tight">{vehicle.rego}</h2>
            {st !== null && (
              <Badge className="shrink-0 bg-background capitalize">
                <span className="size-2 rounded-full ring-1 ring-black/20" style={{ backgroundColor: cssColor(statusColors[st]) }} />{STATES[st]}
              </Badge>
            )}
            {refuelling && (
              <Badge className="shrink-0 border-sky-300/80 bg-sky-50 text-sky-800"><Fuel className="size-3" />Refuelling</Badge>
            )}
          </div>
          <Button aria-label="Close vehicle details" variant="ghost" size="icon" className="-mr-1.5 shrink-0" onClick={onClose}><X /></Button>
        </div>
        <p className="truncate text-sm">{TYPE_LABEL[vehicle.vehicle_type] ?? vehicle.vehicle_type} · {vehicle.model_year} {vehicle.make} {vehicle.model}</p>
        <div className="mt-1 flex min-w-0 items-center gap-3 text-xs text-muted-foreground">
          <span className="flex min-w-0 items-center gap-1"><MapPin className="size-3 shrink-0" /><span className="truncate">{vehicle.depot}, {vehicle.state}</span></span>
          <span className="flex min-w-0 items-center gap-1"><UserRound className="size-3 shrink-0" /><span className="truncate">{vehicle.driver ?? 'Unassigned'}</span></span>
        </div>
      </header>

      {i !== undefined && f && (
        <div className="mx-4 mb-4 rounded-xl border border-border bg-background/60 px-3.5 py-3">
          <div className="flex items-end gap-5">
            <div className="shrink-0 leading-none tabular-nums" aria-label={`${Math.round(f.speed[i])} km/h`}>
              <span className="text-3xl font-semibold tracking-tight">{Math.round(f.speed[i])}</span>
              <span className="ml-1 text-xs text-muted-foreground">km/h</span>
            </div>
            <FuelBar pct={f.fuel[i]} litres={(f.fuel[i] / 100) * vehicle.tank_l} />
          </div>
          {refuelling && fuelEvent && (
            <p className="mt-2.5 flex items-center gap-1.5 rounded-lg bg-sky-50 px-2 py-1 text-[11px] text-sky-900 ring-1 ring-inset ring-sky-200">
              <Fuel className="size-3 shrink-0" />
              <span className="min-w-0 truncate">Refuelling{fuelEvent.fuel_station_name ? ` at ${fuelEvent.fuel_station_name}` : ''} since {fmtClock(fuelEvent.ts_ms, tz)}</span>
            </p>
          )}
          <p className="mt-2.5 text-[11px] text-muted-foreground tabular-nums">
            Updated {(simNow || Date.now()) - f.ts[i] < 86_400_000 ? fmtClock(f.ts[i], tz) : fmtTime(f.ts[i], tz)} · {ago(f.ts[i], simNow || Date.now())}
          </p>
        </div>
      )}

      <div className="thin-scroll flex-1 overflow-y-auto overflow-x-hidden border-t border-border [scrollbar-gutter:stable] [&>section]:pr-1.5">
        <section className="space-y-3 px-4 py-3.5">
          <SectionTitle aside={
            <div role="group" aria-label="History range" className={SEGMENTS}>
              {RANGES.map(r => (
                <button key={r.days} onClick={() => setRange(r.days)} aria-pressed={range === r.days}
                  className={cn(SEGMENT, range === r.days ? 'bg-primary text-primary-foreground' : 'text-foreground hover:bg-accent')}>{r.label}</button>
              ))}
            </div>
          }>Activity</SectionTitle>
          {shownDays.length > 0 && (
            <dl className="flex justify-between gap-3">
              <Stat label="Distance" value={fmtNum(totals.km)} unit="km" />
              <Stat label="Driving" value={fmtNum(totals.h)} unit="h" />
              <Stat label="Fuel used" value={fmtNum(totals.fuel)} unit="L" />
              <Stat label="Events" value={fmtNum(totals.ev)} />
            </dl>
          )}
          {daily.isLoading ? <div className="h-[100px] animate-pulse rounded-lg bg-muted" /> :
            <YearChart days={shownDays} selected={day?.local_date ?? null} onPick={d => { onDay(d); stopReplay() }} />}
        </section>

        {day && (
          <section className="space-y-3 border-t border-border px-4 py-3.5">
            <SectionTitle aside={<Button variant="outline" size="sm" onClick={() => { onDay(null); stopReplay() }}>Back to live</Button>}>
              {fmtDay(day.local_date)}
            </SectionTitle>
            <p className="-mt-2 text-xs text-muted-foreground tabular-nums">
              {fmtNum(day.km)} km · {fmtNum(day.drive_hours, 1)} h driving · {fmtNum(day.fuel_used_l)} L · {day.event_count} events
            </p>
            {span && (
              <div className="space-y-1.5 rounded-xl bg-muted/80 p-2.5">
                <div className="flex items-center gap-2.5">
                  <Button size="icon" aria-label={playing ? 'Pause replay' : 'Play replay'} onClick={() => { if (!playing) { if (replay === null || replay >= span[1]) onReplay(span[0]); onReplayStart() } setPlaying(!playing) }}>
                    {playing ? <Pause /> : <Play />}
                  </Button>
                  <input type="range" aria-label="Replay position" className="min-w-0 flex-1 cursor-pointer accent-neutral-900" min={span[0]} max={span[1]} step={5}
                    value={replay ?? span[0]} onChange={e => { onReplay(+e.target.value) }} />
                </div>
                <div className="flex items-center justify-between pl-0.5 text-xs text-muted-foreground">
                  <span className="tabular-nums">{replay !== null ? fmtClock(from + replay * 1000, tz, true) : 'Ready to replay'}</span>
                  <div role="group" aria-label="Replay speed" className={SEGMENTS}>{SPEEDS.map(s => (
                    <button key={s} onClick={() => setMult(s)} aria-pressed={mult === s}
                      className={cn(SEGMENT, 'px-1.5', mult === s ? 'bg-background text-foreground shadow-sm' : 'text-muted-foreground hover:text-foreground')}>{s}×</button>
                  ))}</div>
                </div>
              </div>
            )}
            <div>
              <h4 className="mb-1 text-xs font-medium text-muted-foreground">Trips{trips.data?.length ? ` · ${trips.data.length}` : ''}</h4>
              {trips.isLoading && <div className="h-12 animate-pulse rounded-lg bg-muted" />}
              {trips.isError && <p className="text-xs text-red-700">Couldn't load trips. <button className="cursor-pointer underline" onClick={() => trips.refetch()}>Retry</button></p>}
              {trips.data?.length === 0 && <p className="text-xs text-muted-foreground">No trips</p>}
              <div className="-mx-2">
                {(trips.data ?? []).map(t => (
                  <button key={t.trip_id} onClick={() => { const p = paths.find(p => p.tripId === t.trip_id); if (p) { onReplay(p.timestamps[0]); onReplayStart(); setPlaying(true) } }}
                    className="flex w-full cursor-pointer items-center justify-between gap-3 rounded-lg px-2 py-1.5 text-left text-xs transition-colors hover:bg-accent">
                    <div className="min-w-0">
                      <div className="truncate font-medium" title={`${t.origin ?? 'Unknown'} → ${t.destination ?? 'Unknown'}`}>{t.origin ?? 'Unknown'} → {t.destination ?? 'Unknown'}</div>
                      <div className="text-muted-foreground tabular-nums">{fmtClock(ts(t.start_ts), tz)} – {fmtClock(ts(t.end_ts), tz)}</div>
                    </div>
                    <span className="shrink-0 tabular-nums">{fmtNum(t.distance_km, 1)}<span className="text-muted-foreground"> km</span></span>
                  </button>
                ))}
              </div>
            </div>
            {(events.data?.length ?? 0) > 0 && (
              <div>
                <h4 className="mb-1 text-xs font-medium text-muted-foreground">Events · {events.data!.length}</h4>
                <div className="-mx-2">
                  {events.data!.slice(0, showAll ? undefined : 8).map((e, k) => (
                    <button key={k} onClick={() => onReplay((ts(e.ts) - from) / 1000)}
                      className="flex w-full cursor-pointer items-center justify-between gap-3 rounded-lg px-2 py-1 text-left text-xs transition-colors hover:bg-accent">
                      <span className="flex min-w-0 items-center gap-2">
                        <span className={cn('size-1.5 shrink-0 rounded-full', EVENT_TONE[e.event_type] ?? 'bg-violet-500')} />
                        <span className="min-w-0 truncate capitalize">{eventLabel(e.event_type)}{eventDetail(e) ? <span className="normal-case text-muted-foreground"> · {eventDetail(e)}</span> : ''}</span>
                      </span>
                      <span className="shrink-0 tabular-nums text-muted-foreground">{fmtClock(ts(e.ts), tz)}</span>
                    </button>
                  ))}
                  {events.data!.length > 8 && (
                    <button onClick={() => setShowAll(!showAll)} className="w-full cursor-pointer rounded-lg px-2 py-1 text-left text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground">
                      {showAll ? 'Show fewer' : `Show all ${events.data!.length}`}
                    </button>
                  )}
                </div>
              </div>
            )}
          </section>
        )}

        <section className="space-y-1.5 border-t border-border px-4 py-3.5">
          <SectionTitle>Maintenance</SectionTitle>
          {maint.isLoading && <div className="h-16 animate-pulse rounded-lg bg-muted" />}
          <ul className="divide-y divide-border/70">
            {(maint.data ?? []).slice(0, 6).map((m, k) => (
              <li key={k} className="py-2 text-xs first:pt-0.5">
                <div className="truncate font-medium" title={m.description || m.maintenance_type}>{m.description || m.maintenance_type}</div>
                <div className="mt-0.5 flex justify-between gap-2 text-muted-foreground tabular-nums">
                  <span>{fmtDate(ts(m.ts))}</span>
                  <span>Odometer {fmtNum(m.odometer_km)} km</span>
                </div>
              </li>
            ))}
          </ul>
          {maint.data?.length === 0 && <p className="text-xs text-muted-foreground">No records</p>}
        </section>
      </div>
    </Card>
  )
}

function decodePolyline6(s: string): [number, number][] {
  const out: [number, number][] = []
  let i = 0, lat = 0, lon = 0
  const next = () => { let r = 0, sh = 0, b; do { b = s.charCodeAt(i++) - 63; r |= (b & 31) << sh; sh += 5 } while (b >= 32); return r & 1 ? ~(r >> 1) : r >> 1 }
  while (i < s.length) { lat += next(); lon += next(); out.push([lon / 1e6, lat / 1e6]) }
  return out
}
