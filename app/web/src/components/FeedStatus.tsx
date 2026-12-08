import { useEffect, useState, useSyncExternalStore } from 'react'
import { feedLag, fmtLag, live } from '@/lib/live'

/** Grace period before a dropped socket is worth mentioning (reconnects normally take < 1 s). */
const RECONNECT_NOTICE_MS = 3000

/** Small pill over the map when the live feed is reconnecting or its newest reading trails real time. */
export function FeedStatus() {
  useSyncExternalStore(live.subscribe, live.getVersion)
  // Re-evaluate on a timer too: a frozen backend stops sending frames, so no store updates would arrive.
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => { const t = setInterval(() => setNow(Date.now()), 2000); return () => clearInterval(t) }, [])
  const lag = feedLag(live.frame, live.receivedAt, now)
  const reconnecting = !live.connected && live.disconnectedAt > 0 && now - live.disconnectedAt > RECONNECT_NOTICE_MS
  const text = reconnecting ? 'Reconnecting to live feed…' : lag?.stale ? `Live feed delayed ${fmtLag(lag.lagMs)}` : null
  if (!text) return null
  return (
    <div role="status" aria-live="polite"
      className="pointer-events-none absolute left-1/2 top-14 z-20 flex -translate-x-1/2 items-center gap-1.5 rounded-full border border-amber-300/80 bg-amber-50/95 px-3 py-1 text-xs font-medium text-amber-900 shadow-sm">
      <span className="size-1.5 animate-pulse rounded-full bg-amber-500" />{text}
    </div>
  )
}
