import type { AutomationEvent, AutomationKind, AutomationRunStatus, AutomationRunTrigger } from '../lib/api'
import { Badge } from './ui'

export const automationKinds: Record<AutomationKind, string> = {
  repo_analysis: 'Repository analysis',
  pr_review: 'Pull request review',
  weekly_report: 'Weekly report',
  docs_freshness: 'Docs freshness',
  security_review: 'Security review',
  performance_review: 'Performance review',
  custom: 'Custom',
}

export const automationEvents: Record<AutomationEvent, string> = {
  'pull.opened': 'Pull request opened',
  'pull.updated': 'Pull request updated',
  push: 'Push',
}

export const runStatuses: Record<AutomationRunStatus, string> = {
  pending: 'Pending',
  running: 'Running',
  completed: 'Completed',
  failed: 'Failed',
  cancelled: 'Cancelled',
}

export const runTriggers: Record<AutomationRunTrigger, string> = {
  schedule: 'Schedule',
  event: 'Event',
  manual: 'Manual',
}

export function RunStatusBadge({ status }: { status: AutomationRunStatus }) {
  const tones = { pending: 'warn', running: 'accent', completed: 'good', failed: 'bad', cancelled: 'neutral' } as const
  return <Badge tone={tones[status]}>{runStatuses[status]}</Badge>
}

export function duration(from: string | null, to: string | null): string {
  if (!from || !to) return ''
  const ms = new Date(to).getTime() - new Date(from).getTime()
  if (!Number.isFinite(ms) || ms < 0) return ''
  const s = Math.round(ms / 1000)
  if (s < 60) return `${s}s`
  const m = Math.floor(s / 60)
  return m < 60 ? `${m}m ${s % 60}s` : `${Math.floor(m / 60)}h ${m % 60}m`
}
