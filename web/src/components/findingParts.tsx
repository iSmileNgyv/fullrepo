import { Link } from 'react-router-dom'
import type { Finding, FindingActor, FindingCategory, FindingSeverity, FindingStatus } from '../lib/api'
import { blobUrl } from '../lib/refs'
import { Badge } from './ui'

export const findingStatuses = {
  open: 'Open',
  confirmed: 'Confirmed',
  dismissed: 'Dismissed',
  false_positive: 'False positive',
  fixed: 'Fixed',
  needs_recheck: 'Needs recheck',
} satisfies Record<FindingStatus, string>

export const findingSeverities = {
  info: 'Info',
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  critical: 'Critical',
} satisfies Record<FindingSeverity, string>

export const findingCategories = {
  security: 'Security',
  bug: 'Bug',
  performance: 'Performance',
  quality: 'Quality',
  documentation: 'Documentation',
  other: 'Other',
} satisfies Record<FindingCategory, string>

export function FindingStatusBadge({ status }: { status: FindingStatus }) {
  const tones = {
    open: 'accent',
    confirmed: 'good',
    dismissed: 'neutral',
    false_positive: 'neutral',
    fixed: 'good',
    needs_recheck: 'warn',
  } as const
  return <Badge tone={tones[status]}>{findingStatuses[status]}</Badge>
}

export function FindingSeverityBadge({ severity }: { severity: FindingSeverity }) {
  const tones = { info: 'neutral', low: 'neutral', medium: 'warn', high: 'bad', critical: 'bad' } as const
  return <Badge tone={tones[severity]}>{findingSeverities[severity]}</Badge>
}

export function FindingActorLabel({ actor }: { actor: FindingActor }) {
  if (actor.actorKind === 'ai') return <Badge tone="accent">{actor.agent || 'AI agent'}</Badge>
  return <span>{actor.email ?? (actor.actorKind === 'human' ? 'Human' : 'System')}</span>
}

export function FindingLocation({ repo, finding }: { repo: string; finding: Finding }) {
  const { path, commitId, lineStart, lineEnd } = finding
  const blob = blobUrl(repo, commitId, path)
  const lines = lineStart === null ? '' : `:${lineStart}${lineEnd === lineStart ? '' : `–${lineEnd}`}`
  return (
    <Link to={lineStart === null ? blob : `${blob}#L${lineStart}`} className="break-all font-mono text-xs">
      {path}{lines}
    </Link>
  )
}
