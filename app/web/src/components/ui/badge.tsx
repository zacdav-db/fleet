import type { HTMLAttributes } from 'react'
import { cn } from '@/lib/utils'

export const Badge = ({ className, ...p }: HTMLAttributes<HTMLSpanElement>) => (
  <span className={cn('inline-flex items-center gap-1 rounded-lg border border-border px-1.5 py-0.5 text-xs font-medium', className)} {...p} />
)
