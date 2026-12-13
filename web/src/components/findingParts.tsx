'use client'

import Link from 'next/link'
import type { Finding, FindingActor, FindingCategory, FindingSeverity, FindingStatus } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { blobUrl, findingsUrl } from '../lib/refs'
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
    <Link href={lineStart === null ? blob : `${blob}#L${lineStart}`} className="break-all font-mono text-xs">
      {path}{lines}
    </Link>
  )
}

export function FindingsTable({ repo, findings }: { repo: string; findings: Finding[] }) {
  return (
    <div className="overflow-x-auto">
      <table className="w-full text-sm" aria-label="Findings">
        <thead className="border-b border-line bg-subtle text-left text-xs text-muted">
          <tr>
            {['Severity', 'Title', 'File', 'Status', 'Reporters', 'Creator', 'Age'].map((heading) => (
              <th key={heading} scope="col" className="whitespace-nowrap px-3 py-1.5 font-medium">{heading}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {findings.map((finding) => (
            <tr key={finding.id} className="border-b border-line align-top last:border-b-0">
              <td className="px-3 py-2"><FindingSeverityBadge severity={finding.severity} /></td>
              <td className="min-w-36 max-w-80 wrap-anywhere px-3 py-2">
                <Link href={findingsUrl(repo, finding.id)} className="font-medium">{finding.title}</Link>
              </td>
              <td className="min-w-32 max-w-64 px-3 py-2"><FindingLocation repo={repo} finding={finding} /></td>
              <td className="whitespace-nowrap px-3 py-2"><FindingStatusBadge status={finding.status} /></td>
              <td className="px-3 py-2">{finding.reporterCount}</td>
              <td className="max-w-52 wrap-anywhere px-3 py-2"><FindingActorLabel actor={finding.createdBy} /></td>
              <td className="whitespace-nowrap px-3 py-2">
                <time dateTime={finding.createdAt} title={fullDate(finding.createdAt)}>{timeAgo(finding.createdAt)}</time>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}
