import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import {
  FindingActorLabel, FindingLocation, FindingSeverityBadge, FindingStatusBadge,
  findingCategories, findingSeverities, findingStatuses,
} from '../components/findingParts'
import { useRepoCtx } from '../components/RepoLayout'
import { Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../components/ui'
import { api } from '../lib/api'
import type { FindingsQuery } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { useFindings } from '../lib/queries'
import { findingsUrl } from '../lib/refs'

function FilterChoices({ name, label, options }: { name: string; label: string; options: Record<string, string> }) {
  return (
    <fieldset className="min-w-0">
      <legend className="mb-1 text-sm font-medium">{label}</legend>
      <div className="flex flex-wrap gap-x-3 gap-y-1">
        {Object.entries(options).map(([value, text]) => (
          <label key={value} className="flex items-center gap-1.5 text-sm">
            <input type="checkbox" name={name} value={value} />
            {text}
          </label>
        ))}
      </div>
    </fieldset>
  )
}

function AgentAccuracy({ repo }: { repo: string }) {
  const stats = useQuery({
    queryKey: ['findings', repo, 'stats'],
    queryFn: () => api.findingStats(repo),
  })
  if (stats.isPending) return <Spinner />
  if (stats.isError) return <ErrorBox error={stats.error} />
  if (stats.data.agents.length === 0) return <Empty>No findings reported in the last 90 days.</Empty>

  return (
    <div className="overflow-x-auto">
      <table className="w-full text-sm">
        <caption className="px-3 py-2 text-left text-xs text-muted">Last 90 days</caption>
        <thead className="border-b border-line bg-subtle text-left text-xs text-muted">
          <tr>
            {['Agent', 'Actor', 'Reported', 'Confirmed', 'False positive', 'Dismissed', 'Fixed', 'Open', 'Precision'].map((heading) => (
              <th key={heading} scope="col" className="whitespace-nowrap px-3 py-1.5 font-medium">{heading}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {stats.data.agents.map((row) => (
            <tr key={JSON.stringify([row.actorKind, row.agent])} className="border-b border-line last:border-b-0">
              <td className="px-3 py-2">{row.agent || '—'}</td>
              <td className="px-3 py-2">{row.actorKind === 'ai' ? 'AI' : 'Human'}</td>
              <td className="px-3 py-2">{row.reported}</td>
              <td className="px-3 py-2">{row.confirmed}</td>
              <td className="px-3 py-2">{row.falsePositive}</td>
              <td className="px-3 py-2">{row.dismissed}</td>
              <td className="px-3 py-2">{row.fixed}</td>
              <td className="px-3 py-2">{row.open}</td>
              <td className="px-3 py-2">
                {row.precision === null ? <span title="No confirmed, fixed, or false-positive findings">—</span> : percent.format(row.precision)}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

const percent = new Intl.NumberFormat('en', { style: 'percent', maximumFractionDigits: 1 })

export default function FindingsPage() {
  const { key: repo, refs } = useRepoCtx()
  const [filters, setFilters] = useState<FindingsQuery>({})
  const [showStats, setShowStats] = useState(false)
  const list = useFindings(repo, filters)
  const findings = list.data?.pages.flatMap((page) => page.findings) ?? []

  return (
    <div className="space-y-4">
      <h1 className="text-lg font-semibold">Findings</h1>
      <Box title="Filters">
        <form
          className="space-y-3 p-3"
          onSubmit={(event) => {
            event.preventDefault()
            const form = new FormData(event.currentTarget)
            const blocking = form.get('blocking')
            setFilters({
              status: form.getAll('status') as FindingsQuery['status'],
              severity: form.getAll('severity') as FindingsQuery['severity'],
              category: (form.get('category') || undefined) as FindingsQuery['category'],
              branch: String(form.get('branch') ?? '').trim() || undefined,
              blocking: blocking === '' ? undefined : blocking === 'true',
            })
          }}
          onReset={() => setFilters({})}
        >
          <FilterChoices name="status" label="Status" options={findingStatuses} />
          <FilterChoices name="severity" label="Severity" options={findingSeverities} />
          <div className="grid gap-3 sm:grid-cols-3">
            <label className="min-w-0 text-sm font-medium">
              Category
              <select name="category" className={`mt-1 ${input}`}>
                <option value="">All categories</option>
                {Object.entries(findingCategories).map(([value, label]) => (
                  <option key={value} value={value}>{label}</option>
                ))}
              </select>
            </label>
            <label className="min-w-0 text-sm font-medium">
              Branch
              <input name="branch" className={`mt-1 ${input}`} list="finding-branches" placeholder="All branches" />
              <datalist id="finding-branches">
                {Object.keys(refs?.branches ?? {}).sort().map((branch) => <option key={branch} value={branch} />)}
              </datalist>
            </label>
            <label className="min-w-0 text-sm font-medium">
              Blocking
              <select name="blocking" className={`mt-1 ${input}`}>
                <option value="">Any</option>
                <option value="true">Blocking</option>
                <option value="false">Non-blocking</option>
              </select>
            </label>
          </div>
          <div className="flex flex-wrap gap-2">
            <button type="submit" className={btnPrimary}>Apply filters</button>
            <button type="reset" className={btn}>Reset</button>
          </div>
        </form>
      </Box>
      <Box>
        {list.isPending ? <Spinner /> : list.isError && !list.data ? <ErrorBox error={list.error} /> : findings.length === 0 ? (
          <Empty>No findings match these filters.</Empty>
        ) : (
          <>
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
                        <Link to={findingsUrl(repo, finding.id)} className="font-medium">{finding.title}</Link>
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
            {list.isError && <ErrorBox error={list.error} />}
            {list.hasNextPage && (
              <div className="border-t border-line p-3 text-center">
                <button type="button" className={btn} onClick={() => void list.fetchNextPage()} disabled={list.isFetching}>
                  {list.isFetchingNextPage ? 'Loading…' : 'Load more'}
                </button>
              </div>
            )}
          </>
        )}
      </Box>
      <Box>
        <details onToggle={(event) => setShowStats(event.currentTarget.open)}>
          <summary className="cursor-pointer bg-subtle px-3 py-2 text-sm font-semibold">Agent accuracy</summary>
          {showStats && <AgentAccuracy repo={repo} />}
        </details>
      </Box>
    </div>
  )
}
