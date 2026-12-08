import { clsx, type ClassValue } from 'clsx'
import { twMerge } from 'tailwind-merge'

export const cn = (...inputs: ClassValue[]) => twMerge(clsx(inputs))

export const fmtTime = (ms: number, tz?: string) =>
  new Date(ms).toLocaleString('en-AU', { timeZone: tz, hour: '2-digit', minute: '2-digit', day: 'numeric', month: 'short' })

export const fmtNum = (v: number, d = 0) => v.toLocaleString('en-AU', { maximumFractionDigits: d, minimumFractionDigits: d })
