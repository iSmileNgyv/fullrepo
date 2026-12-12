'use client'

import Link from 'next/link'
import { useQueryParams } from '../lib/queryParams'
import { useQuery } from '@tanstack/react-query'
import { GitPullRequest, Plus } from 'lucide-react'
import { api } from '../lib/api'
import type { PullStatus } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { pullsUrl } from '../lib/refs'
import { BranchFlow, PullStatusBadge } from '../components/pullParts'
import { useRepoCtx } from '../components/RepoLayout'
import { Box, btnPrimary, Empty, ErrorBox, Spinner } from '../components/ui'

const tabs: { key: string; label: string; status?: PullStatus }[] = [
  { key: 'open', label: 'Open', status: 'OPEN' },
  { key: 'merged', label: 'Merged', status: 'MERGED' },
  { key: 'closed', label: 'Closed', status: 'CLOSED' },
  { key: 'all', label: 'All' },
]

export default function PullsPage() {
  const { key, perms } = useRepoCtx()
  const [params, setParams] = useQueryParams()
  const tab = tabs.find((t) => t.key === params.get('status')) ?? tabs[0]
  const list = useQuery({
    queryKey: ['pulls', key, tab.key],
    queryFn: () => api.pulls(key, tab.status),
  })

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h1 className="page-title">Pull requests</h1>
        {perms?.permissions.canPush && (
          <Link href={pullsUrl(key, 'new')} className={`${btnPrimary} hover:no-underline`}>
            <Plus className="h-4 w-4" aria-hidden /> New pull request
          </Link>
        )}
      </div>
      <Box
        title={
          <div className="flex gap-1 overflow-x-auto" role="tablist" aria-label="Status">
            {tabs.map((t) => (
              <button
                key={t.key}
                type="button"
                role="tab"
                aria-selected={t.key === tab.key}
                onClick={() => setParams(t.key === 'open' ? {} : { status: t.key })}
                className={`rounded px-2 py-0.5 text-sm ${t.key === tab.key ? 'bg-inset font-semibold' : 'font-normal text-muted hover:bg-inset'}`}
              >
                {t.label}
              </button>
            ))}
          </div>
        }
      >
        {list.isPending ? (
          <Spinner />
        ) : list.isError ? (
          <ErrorBox error={list.error} />
        ) : list.data.pullRequests.length === 0 ? (
          <Empty>No {tab.status ? tab.label.toLowerCase() : ''} pull requests.</Empty>
        ) : (
          <ul>
            {list.data.pullRequests.map((pr) => (
              <li key={pr.id} className="flex items-start gap-3 border-b border-line px-3 py-2.5 last:border-b-0">
                <GitPullRequest className="mt-1 h-4 w-4 shrink-0 text-muted" aria-hidden />
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <Link href={pullsUrl(key, pr.id)} className="wrap-anywhere font-medium">{pr.title}</Link>
                    <PullStatusBadge status={pr.status} />
                  </div>
                  <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted">
                    <span>#{pr.id}</span>
                    <BranchFlow source={pr.sourceBranch} target={pr.targetBranch} />
                    <span className="wrap-anywhere">by {pr.createdBy}</span>
                    <time dateTime={pr.createdAt} title={fullDate(pr.createdAt)}>{timeAgo(pr.createdAt)}</time>
                  </div>
                </div>
              </li>
            ))}
          </ul>
        )}
      </Box>
    </div>
  )
}
