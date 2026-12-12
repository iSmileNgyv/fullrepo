'use client'

import Link from 'next/link'
import { useRouter } from 'next/navigation'
import { useQuery } from '@tanstack/react-query'
import { ArrowRight } from 'lucide-react'
import { api } from '../lib/api'
import { shortId } from '../lib/format'
import { commitUrl, compareUrl } from '../lib/refs'
import dynamic from 'next/dynamic'
import { useRouteTail } from '../components/codeParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Box, ErrorBox, Spinner } from '../components/ui'

const DiffView = dynamic(() => import('../components/DiffView').then((module) => module.DiffView), {
  loading: () => <Spinner label="Loading diff viewer" />,
})

export default function ComparePage() {
  const { key, refs } = useRepoCtx()
  const spec = useRouteTail()
  const { push: navigate } = useRouter()
  // Split `<base>...<head>`: prefer a split where both sides are known refs, else the first one.
  const names = [...Object.keys(refs?.branches ?? {}), ...Object.keys(refs?.tags ?? {})]
  let base = ''
  let head = ''
  for (let i = spec.indexOf('...'); i >= 0; i = spec.indexOf('...', i + 1)) {
    const b = spec.slice(0, i)
    const h = spec.slice(i + 3)
    if (names.includes(b) && names.includes(h)) {
      base = b
      head = h
      break
    }
    if (!base) {
      base = b
      head = h
    }
  }
  const diff = useQuery({
    queryKey: ['compare', key, base, head],
    queryFn: () => api.compare(key, base, head),
    enabled: !!base && !!head,
    retry: false,
  })

  return (
    <div>
      <div className="mb-4 flex flex-wrap items-center gap-2">
        <h1 className="mr-2 page-title">Comparing changes</h1>
        <span className="text-xs text-muted">base</span>
        <RefSelector refs={refs} current={base} onSelect={(r) => navigate(compareUrl(key, r, head))} />
        <ArrowRight className="h-4 w-4 text-muted" aria-hidden />
        <span className="text-xs text-muted">compare</span>
        <RefSelector refs={refs} current={head} onSelect={(r) => navigate(compareUrl(key, base, r))} />
      </div>
      {!spec.includes('...') ? (
        <ErrorBox error={new Error('Expected <base>...<head>')} />
      ) : diff.isPending ? (
        <Spinner />
      ) : diff.isError ? (
        <ErrorBox error={diff.error} />
      ) : (
        <>
          <Box className="mb-4">
            <div className="flex flex-wrap gap-x-6 gap-y-1 p-3 text-sm">
              {diff.data.baseCommitId && (
                <span>
                  Base <Link href={commitUrl(key, diff.data.baseCommitId)} className="font-mono">{shortId(diff.data.baseCommitId)}</Link>
                </span>
              )}
              <span>
                Head <Link href={commitUrl(key, diff.data.headCommitId)} className="font-mono">{shortId(diff.data.headCommitId)}</Link>
              </span>
              {diff.data.identical && <span className="text-muted">The two refs are identical.</span>}
            </div>
          </Box>
          <DiffView diff={diff.data} />
        </>
      )}
    </div>
  )
}
