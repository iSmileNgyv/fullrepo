'use client'

import { useMemo, useState } from 'react'
import Link from 'next/link'
import { useQueries, useQuery } from '@tanstack/react-query'
import { ArrowUpRight, BookMarked, Cpu, GitBranch, GitPullRequest, Globe, History, Lock, Plug, Plus, Search } from 'lucide-react'
import { api, ApiError } from '../lib/api'
import type { CheckpointBrief, RepositoryInfo, Runner } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { tasksUrl } from '../lib/refs'
import { ErrorBox, PageHeader, Skeleton, Stat, StatusDot } from '../components/ui'
import type { Tone } from '../components/ui'
import { NewRepositoryDialog } from './NewRepositoryDialog'

/** Per-repository figures are fetched for the most recently updated repositories only. */
const FAN_OUT = 12

const initials = (name: string) => (name.match(/[A-Za-z0-9]+/g) ?? ['?']).slice(0, 2).map((word) => word[0]).join('').toUpperCase()

const updated = (repo: RepositoryInfo) => Date.parse(repo.updatedAt ?? repo.createdAt)

const runnerTone: Record<Runner['status'], Tone> = { online: 'good', paused: 'warn', offline: 'idle', unsupported: 'bad' }
const runnerLabel: Record<Runner['status'], string> = { online: 'Online', paused: 'Paused', offline: 'Offline', unsupported: 'Update required' }

const visibilities = [
  { key: 'all', label: 'All' },
  { key: 'private', label: 'Private' },
  { key: 'public', label: 'Public' },
] as const

export default function Dashboard() {
  const repos = useQuery({ queryKey: ['repositories'], queryFn: api.repositories })
  const runners = useQuery({ queryKey: ['runners'], queryFn: api.runners, retry: false })
  const [creating, setCreating] = useState(false)
  const [filter, setFilter] = useState('')
  const [visibility, setVisibility] = useState<(typeof visibilities)[number]['key']>('all')
  const [sort, setSort] = useState<'activity' | 'name'>('activity')

  const recent = useMemo(() => [...(repos.data ?? [])].sort((a, b) => updated(b) - updated(a)).slice(0, FAN_OUT), [repos.data])
  const pulls = useQueries({
    queries: recent.map((repo) => ({
      queryKey: ['pulls', repo.key, 'OPEN'],
      queryFn: () => api.pulls(repo.key, 'OPEN'),
      retry: false,
    })),
  })
  const checkpoints = useQueries({
    queries: recent.map((repo) => ({
      queryKey: ['checkpoints', repo.key, 'latest'],
      queryFn: () => api.checkpoints(repo.key, { limit: 5 }),
      retry: false,
    })),
  })

  const total = repos.data?.length ?? 0
  const privateCount = repos.data?.filter((repo) => repo.privateRepo).length ?? 0
  const scope = total > FAN_OUT ? `in the ${FAN_OUT} most recently updated` : `across ${total} ${total === 1 ? 'repository' : 'repositories'}`
  const openPulls = new Map(recent.map((repo, index) => [repo.key, pulls[index]?.data?.totalCount]))
  const pullsReady = repos.isSuccess && pulls.every((query) => !query.isPending)
  const openPullTotal = pulls.reduce((sum, query) => sum + (query.data?.totalCount ?? 0), 0)

  const latest: (CheckpointBrief & { repo: RepositoryInfo })[] = recent
    .flatMap((repo, index) => (checkpoints[index]?.data?.checkpoints ?? []).map((checkpoint) => ({ ...checkpoint, repo })))
    .sort((a, b) => Date.parse(b.createdAt) - Date.parse(a.createdAt))
  const checkpointsReady = repos.isSuccess && checkpoints.every((query) => !query.isPending)

  const devices = runners.data?.runners ?? []
  const online = devices.filter((runner) => runner.status === 'online').length
  const runnersDisabled = runners.error instanceof ApiError && runners.error.code === 'runners_disabled'

  const q = filter.trim().toLowerCase()
  const shown = (repos.data ?? [])
    .filter((repo) => visibility === 'all' || repo.privateRepo === (visibility === 'private'))
    .filter((repo) => !q || repo.name.toLowerCase().includes(q) || repo.key.toLowerCase().includes(q) || (repo.description ?? '').toLowerCase().includes(q))
    .sort((a, b) => (sort === 'activity' ? updated(b) - updated(a) : 0) || a.name.localeCompare(b.name))

  return (
    <>
      <PageHeader
        title="Dashboard"
        subtitle="Repositories, devices and AI handoffs on this FullRepo server"
        actions={<>
          <Link className="button" href="/connect"><Plug size={15} aria-hidden /> Connect AI</Link>
          <button type="button" className="button button--primary" onClick={() => setCreating(true)}><Plus size={15} aria-hidden /> New repository</button>
        </>}
      />

      <div className="stat-strip" aria-label="Summary">
        <Stat icon={BookMarked} label="Repositories" value={repos.data ? total : undefined}
          meta={repos.data && `${privateCount} private · ${total - privateCount} public`} />
        <Stat icon={GitPullRequest} label="Open pull requests" value={pullsReady ? openPullTotal : undefined}
          meta={repos.data && scope} />
        <Stat icon={Cpu} label="Devices online" value={runners.isPending ? undefined : runners.isError ? '—' : `${online} / ${devices.length}`}
          meta={runners.isError ? (runnersDisabled ? 'Runners are not enabled on this server' : 'Unavailable') : devices.length === 0 && !runners.isPending ? 'No devices enrolled' : `${devices.filter((runner) => runner.status === 'paused').length} paused`} />
        <Stat icon={History} label="AI checkpoints" value={checkpointsReady ? latest.length : undefined}
          meta={checkpointsReady && (latest[0] ? `Latest ${timeAgo(latest[0].createdAt)}` : 'Tasks with a saved handoff')} />
      </div>

      <div className="split section">
        <section aria-labelledby="repositories-title" className="min-w-0">
          <div className="section-header">
            <div>
              <h2 id="repositories-title" className="section-title">Repositories</h2>
              <p className="section-note">Source, reviews and AI context, one per project</p>
            </div>
          </div>
          <div className="toolbar">
            <label className="toolbar-search">
              <Search size={15} aria-hidden />
              <input placeholder="Search repositories…" value={filter} onChange={(event) => setFilter(event.target.value)} aria-label="Search repositories" />
            </label>
            <div className="segmented" role="group" aria-label="Visibility">
              {visibilities.map(({ key, label }) => (
                <button key={key} type="button" aria-pressed={visibility === key} onClick={() => setVisibility(key)}>{label}</button>
              ))}
            </div>
            <span className="toolbar-spacer" />
            <select className="select" value={sort} onChange={(event) => setSort(event.target.value === 'name' ? 'name' : 'activity')} aria-label="Sort repositories">
              <option value="activity">Recently updated</option>
              <option value="name">Name A–Z</option>
            </select>
          </div>
          {repos.isPending ? <Skeleton label="Loading repositories" /> : repos.isError ? <ErrorBox error={repos.error} /> : (
            <>
              <div className="dt-wrap">
                <table className="dt">
                  <thead>
                    <tr>
                      <th scope="col">Repository</th>
                      <th scope="col" className="hide-sm hide-md">Default branch</th>
                      <th scope="col" className="hide-sm">Visibility</th>
                      <th scope="col" className="num hide-sm">Open PRs</th>
                      <th scope="col" className="num">Updated</th>
                    </tr>
                  </thead>
                  <tbody>
                    {shown.length === 0 ? (
                      <tr><td colSpan={5} className="empty-note">{q || visibility !== 'all' ? 'No repositories match these filters.' : 'No repositories yet. Create one to start.'}</td></tr>
                    ) : shown.map((repo) => {
                      const prs = openPulls.get(repo.key)
                      return (
                        <tr key={repo.id}>
                          <td className="fill">
                            <Link className="dt-primary" href={`/${encodeURIComponent(repo.key)}`} prefetch={false}>
                              <span className="mark">{initials(repo.name)}</span>
                              <span className="min-w-0">
                                <strong>{repo.name}</strong>
                                <small>{repo.description || repo.key}</small>
                              </span>
                            </Link>
                          </td>
                          <td className="hide-sm hide-md"><span className="status mono text-muted"><GitBranch size={13} aria-hidden />{repo.defaultBranch}</span></td>
                          <td className="hide-sm">
                            <span className="chip">{repo.privateRepo ? <Lock size={11} aria-hidden /> : <Globe size={11} aria-hidden />}{repo.privateRepo ? 'Private' : 'Public'}</span>
                          </td>
                          <td className="num hide-sm">
                            {prs === undefined ? <span className="text-hint">—</span> : prs > 0
                              ? <Link href={`/${encodeURIComponent(repo.key)}/pulls`}>{prs}</Link> : <span className="text-muted">0</span>}
                          </td>
                          <td className="num text-muted"><time dateTime={repo.updatedAt ?? repo.createdAt} title={fullDate(repo.updatedAt ?? repo.createdAt)}>{timeAgo(repo.updatedAt ?? repo.createdAt)}</time></td>
                        </tr>
                      )
                    })}
                  </tbody>
                </table>
              </div>
              <div className="dt-footer">
                <span>{shown.length} of {total} {total === 1 ? 'repository' : 'repositories'}</span>
                {total > FAN_OUT && <span>Open PRs shown for the {FAN_OUT} most recently updated</span>}
              </div>
            </>
          )}
        </section>

        <div className="stack">
          <section className="panel" aria-labelledby="devices-title">
            <header className="panel-header">
              <h2 id="devices-title" className="panel-title"><Cpu size={15} aria-hidden /> Devices</h2>
              {devices.length > 0 && <span className="section-note">{online} online</span>}
            </header>
            {runners.isPending ? <div className="panel-body"><Skeleton label="Loading devices" /></div> : runners.isError ? (
              <p className="empty-note">{runnersDisabled ? 'Runners are not enabled on this server.' : (runners.error as Error).message}</p>
            ) : devices.length === 0 ? (
              <p className="empty-note"><strong>No devices yet</strong>Register this computer with <code className="mono">fr agent setup</code> to run workspaces on it.</p>
            ) : (
              <ul className="row-list">
                {devices.slice(0, 6).map((runner) => (
                  <li key={runner.id} className="row-item">
                    <span className="mark"><Cpu size={15} aria-hidden /></span>
                    <div className="grow">
                      <div className="row-title"><span>{runner.name}</span><span className="chip">{runner.kind === 'native' ? 'Native' : 'Sandbox'}</span></div>
                      <div className="row-meta">
                        {runner.host && <span className="truncate">{runner.host}</span>}
                        {runner.version && <span className="mono">v{runner.version}</span>}
                        <span>{runner.connected ? 'Connected now' : runner.lastSeenAt ? `Seen ${timeAgo(runner.lastSeenAt)}` : 'Never connected'}</span>
                      </div>
                    </div>
                    <StatusDot tone={runnerTone[runner.status]}>{runnerLabel[runner.status]}</StatusDot>
                  </li>
                ))}
              </ul>
            )}
          </section>

          <section className="panel" aria-labelledby="checkpoints-title">
            <header className="panel-header">
              <h2 id="checkpoints-title" className="panel-title"><History size={15} aria-hidden /> Latest AI checkpoints</h2>
            </header>
            {!checkpointsReady ? <div className="panel-body"><Skeleton label="Loading checkpoints" /></div> : latest.length === 0 ? (
              <p className="empty-note"><strong>No checkpoints</strong>AI clients save one with <code className="mono">save_checkpoint</code> so another client can continue the task.</p>
            ) : (
              <ul className="row-list">
                {latest.slice(0, 6).map((checkpoint) => (
                  <li key={`${checkpoint.repo.key}-${checkpoint.id}`}>
                    <Link className="row-item" href={tasksUrl(checkpoint.repo.key, checkpoint.taskRef)} prefetch={false}>
                      <div className="grow">
                        <div className="row-title"><span className="mono">{checkpoint.taskRef}</span><span className="chip chip--mono">v{checkpoint.version}</span></div>
                        {checkpoint.summary.nextAction && <p className="row-meta"><span className="truncate">Next: {checkpoint.summary.nextAction}</span></p>}
                        <div className="row-meta">
                          <span>{checkpoint.repo.name}</span>
                          <span>{checkpoint.author.agent ?? (checkpoint.author.actorKind === 'ai' ? 'AI client' : 'Person')}</span>
                          <time dateTime={checkpoint.createdAt} title={fullDate(checkpoint.createdAt)}>{timeAgo(checkpoint.createdAt)}</time>
                        </div>
                      </div>
                      <ArrowUpRight size={14} className="text-hint" aria-hidden />
                    </Link>
                  </li>
                ))}
              </ul>
            )}
            {checkpointsReady && <footer className="panel-footer">Your own checkpoints, {scope}</footer>}
          </section>
        </div>
      </div>
      {creating && <NewRepositoryDialog onClose={() => setCreating(false)} />}
    </>
  )
}
