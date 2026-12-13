'use client'

import Link from 'next/link'
import { useQuery } from '@tanstack/react-query'
import { Tag } from 'lucide-react'
import { api } from '../lib/api'
import { fullDate, shortId, timeAgo } from '../lib/format'
import { commitUrl } from '../lib/refs'
import { useRepoCtx } from '../components/RepoLayout'
import { Badge, Box, Empty, ErrorBox, Spinner, PageHeader } from '../components/ui'

export default function ReleasesPage() {
  const { key, info } = useRepoCtx()
  const q = useQuery({ queryKey: ['releases', key], queryFn: () => api.releases(key) })
  if (q.isPending) return <Spinner />
  if (q.isError) return <ErrorBox error={q.error} />
  return (
    <div>
      <PageHeader title="Releases" subtitle="Published versions of this repository and their assets" />
      {q.data.length === 0 ? (
        <Box>
          <Empty>{info.releaseEnabled ? 'No releases yet.' : 'Release mode is not enabled for this repository.'}</Empty>
        </Box>
      ) : (
        <div className="space-y-3">
          {q.data.map((r, i) => (
            <Box key={r.id}>
              <div className="p-4">
                <div className="mb-1 flex flex-wrap items-center gap-2">
                  <Tag className="h-4 w-4 text-muted" aria-hidden />
                  <span className="text-base font-semibold">{r.version}</span>
                  {i === 0 && <Badge tone="good">Latest</Badge>}
                  {r.versionType && <Badge>{r.versionType.toLowerCase()}</Badge>}
                </div>
                <div className="mb-2 text-xs text-muted" title={fullDate(r.createdAt)}>
                  {r.createdBy ?? 'unknown'} released {timeAgo(r.createdAt)} · snapshot{' '}
                  <Link href={commitUrl(key, r.snapshotCommitId)} className="font-mono">
                    {shortId(r.snapshotCommitId)}
                  </Link>
                </div>
                {r.message && <p className="whitespace-pre-wrap text-sm">{r.message}</p>}
                {r.tasks.length > 0 && (
                  <ul className="mt-2 flex flex-wrap gap-2">
                    {r.tasks.map((t) => (
                      <li key={t.jiraIssueKey}>
                        <Badge>{t.jiraIssueKey}</Badge>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </Box>
          ))}
        </div>
      )}
    </div>
  )
}
