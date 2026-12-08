import { Activity, ChevronDown, ChevronUp } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Card } from '@/components/ui/card'
import type { Vehicle } from '@/lib/api'
import { EVENT_TONE, eventDetail, eventKey, eventLabel, useLiveEvents, type LiveEvent } from '@/lib/events'
import { cn } from '@/lib/utils'

const time = (ms: number, seconds = true) => new Date(ms).toLocaleTimeString('en-AU', {
  hour: '2-digit', minute: '2-digit', ...(seconds && { second: '2-digit' }), hourCycle: 'h23', timeZone: 'Australia/Sydney',
})

export function EventFeed({ vehicles, onSelect, onFocus }: { vehicles: Vehicle[]; onSelect: (id: number) => void; onFocus?: (e: LiveEvent) => void }) {
  const events = useLiveEvents()
  const [open, setOpen] = useState(true)
  const [heldEvents, setHeldEvents] = useState<LiveEvent[] | null>(null)
  const shown = heldEvents ?? events
  const pending = useMemo(() => {
    if (!heldEvents) return 0
    const heldKeys = new Set(heldEvents.map(eventKey))
    return events.filter(e => !heldKeys.has(eventKey(e))).length
  }, [events, heldEvents])
  const byId = useMemo(() => new Map(vehicles.map(v => [v.vehicle_id, v])), [vehicles])

  // Sits just right of the sidebar (left-3 + w-80 + 12px gap), bottom-aligned with it,
  // and narrows rather than sliding under the vehicle panel on small screens.
  return (
    <Card className="absolute bottom-3 left-[344px] z-10 w-[360px] max-w-[calc(100vw-344px-404px)] min-w-64 overflow-hidden bg-card/95"
      onPointerLeave={() => setHeldEvents(null)}>
      <div className="relative">
        <button onClick={() => { setHeldEvents(null); setOpen(o => !o) }} aria-expanded={open}
          className={cn('flex h-10 w-full cursor-pointer items-center gap-2 px-3.5 pr-10 text-sm font-medium transition-colors hover:bg-accent/60', pending > 0 && 'pr-24')}>
          <Activity className="size-4 shrink-0 text-emerald-600" />
          <span>Live events</span>
          <span className="truncate text-xs font-normal text-muted-foreground">{shown.length ? `latest ${time(shown[0].ts_ms, false)}` : 'waiting…'}</span>
          <span className="absolute right-3.5 text-muted-foreground">{open ? <ChevronDown className="size-4" /> : <ChevronUp className="size-4" />}</span>
        </button>
        {pending > 0 && <button type="button" onClick={() => setHeldEvents(events)}
          className="absolute right-9 top-1/2 -translate-y-1/2 cursor-pointer rounded-full bg-accent px-2 py-0.5 text-xs font-medium hover:bg-accent/70">
          {pending} new
        </button>}
      </div>
      {open && (
        <div className="thin-scroll max-h-56 overflow-y-auto border-t border-border p-1.5"
          onPointerEnter={e => { if (e.pointerType !== 'touch') setHeldEvents(previous => previous ?? events) }}>
          {shown.length === 0 && <p className="px-2 py-3 text-center text-xs text-muted-foreground">No events yet</p>}
          {shown.slice(0, 60).map(e => {
            const v = byId.get(e.vehicle_id)
            const detail = eventDetail(e)
            return (
              <button key={eventKey(e)} onClick={() => onFocus ? onFocus(e) : onSelect(e.vehicle_id)}
                className="flex h-7 w-full cursor-pointer items-center gap-2.5 rounded-lg px-2 text-left text-xs transition-colors hover:bg-accent">
                <span className={cn('size-2 shrink-0 rounded-full', EVENT_TONE[e.event_type] ?? 'bg-violet-500')} />
                <span className="w-[4.75rem] shrink-0 truncate font-medium tabular-nums">{v?.rego ?? e.vehicle_id}</span>
                <span className="min-w-0 flex-1 truncate">
                  <span className="capitalize">{eventLabel(e.event_type)}</span>
                  {detail && <span className="text-muted-foreground"> · {detail}</span>}
                </span>
                <span className="shrink-0 tabular-nums text-muted-foreground">{time(e.ts_ms)}</span>
              </button>
            )
          })}
        </div>
      )}
    </Card>
  )
}
