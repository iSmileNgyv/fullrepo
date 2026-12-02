import { ArrowRight } from 'lucide-react'
import type { PullStatus } from '../lib/api'
import { Badge } from './ui'

const labels: Record<PullStatus, string> = { OPEN: 'Open', MERGED: 'Merged', CLOSED: 'Closed' }

export function PullStatusBadge({ status }: { status: PullStatus }) {
  const tone = status === 'OPEN' ? 'good' : status === 'MERGED' ? 'accent' : 'bad'
  return <Badge tone={tone}>{labels[status]}</Badge>
}

export function BranchFlow({ source, target }: { source: string; target: string }) {
  return (
    <span className="inline-flex flex-wrap items-center gap-1 text-xs">
      <code className="break-all rounded bg-inset px-1.5 py-0.5">{source}</code>
      <ArrowRight className="h-3 w-3 text-muted" aria-hidden />
      <code className="break-all rounded bg-inset px-1.5 py-0.5">{target}</code>
    </span>
  )
}
