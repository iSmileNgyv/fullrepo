'use client'

import Link from 'next/link'
import type { RuleDetails, RuleKind } from '../lib/api'
import { shortId } from '../lib/format'
import { commitUrl, findingsUrl } from '../lib/refs'

export const ruleLabels: Record<RuleKind, string> = {
  blocked_paths: 'Blocked paths',
  protected_paths: 'Protected paths',
  branch_review: 'Branch review',
  secret_scan: 'Secret scanning',
  commit_task_reference: 'Commit task reference',
  ai_changes_human_approval: 'Human approval for AI changes',
  findings_block_merge: 'Findings that block merges',
}

export function RuleDetailList({ details, repo }: { details?: RuleDetails | null; repo?: string }) {
  const { paths, commits, findings } = details ?? {}
  if (!paths?.length && !commits?.length && !findings?.length) return null
  return (
    <ul className="mt-1 list-disc space-y-0.5 pl-5 text-xs text-muted">
      {[...new Set(paths)].map((path) => <li key={`path-${path}`}><code className="break-all">{path}</code></li>)}
      {[...new Set(commits)].map((id) => (
        <li key={`commit-${id}`}>
          Commit {repo ? <Link href={commitUrl(repo, id)} title={id} className="font-mono">{shortId(id)}</Link> : <code className="break-all">{id}</code>}
        </li>
      ))}
      {[...new Set(findings)].map((id) => (
        <li key={`finding-${id}`}>{repo ? <Link href={findingsUrl(repo, id)}>Finding #{id}</Link> : `Finding #${id}`}</li>
      ))}
    </ul>
  )
}
