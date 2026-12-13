'use client'

import { useMemo, useState } from 'react'
import Link from 'next/link'
import { useQueries, useQuery } from '@tanstack/react-query'
import { Activity, ArrowRight, Box as BoxIcon, BookMarked, Cpu, GitBranch, GitPullRequest, Globe, History, Lock, Plug, Plus, Search, SquareTerminal } from 'lucide-react'
import { api } from '../lib/api'
import type { CheckpointBrief, Execution, RepositoryInfo } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { tasksUrl } from '../lib/refs'
import { ErrorBox, PageHeader, Skeleton, Stat, StatusDot } from '../components/ui'
import { Collapsible, ExecutionState, RuntimeOff, WorkspaceState, duration, executionUrl, runnerTones, runtimeUnavailable, workspaceTitle, workspaceUrl } from '../components/runtimeParts'
import { NewRepositoryDialog } from './NewRepositoryDialog'

/** Per-repository figures are fetched for the most recently updated repositories only. */
const FAN_OUT = 12

const initials = (name: string) => (name.match(/[A-Za-z0-9]+/g) ?? ['?']).slice(0, 2).map((word) => word[0]).join('').toUpperCase()

const updated = (repo: RepositoryInfo) => Date.parse(repo.updatedAt ?? repo.createdAt)

type ActivityItem =
  | { kind: 'execution'; at: string; execution: Execution }
  | { kind: 'checkpoint'; at: string; checkpoint: CheckpointBrief & { repo: RepositoryInfo } }

const visibilities = [
  { key: 'all', label: 'All' },
  { key: 'private', label: 'Private' },
  { key: 'public', label: 'Public' },
] as const

export default function Dashboard() {
  const repos = useQuery({ queryKey: ['repositories'], queryFn: api.repositories })
  const runners = useQuery({ queryKey: ['runners'], queryFn: api.runners, retry: false })
  const openWorkspaces = useQuery({ queryKey: ['workspaces', '*', 'open', 'dashboard'], queryFn: () => api.workspaces({ status: 'open', limit: 6 }), retry: false })
  const running = useQuery({
    queryKey: ['executions', '*', 'active', 'dashboard'],
    queryFn: () => api.executions({ status: 'active', limit: 6 }),
    retry: false,
    refetchInterval: (query) => (query.state.data?.executions.length ? 5000 : 30000),
  })
  const recentRuns = useQuery({ queryKey: ['executions', '*', 'finished', 'dashboard'], queryFn: () => api.executions({ status: 'finished', limit: 8 }), retry: false })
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

  const repoNames = new Map((repos.data ?? []).map((repo) => [repo.key, repo.name]))
  const repoName = (key: string) => repoNames.get(key) ?? key
  const devices = runners.data?.runners ?? []
  const online = devices.filter((runner) => runner.status === 'online').length
  const runtimeOff = runtimeUnavailable(runners.error)
  const activity: ActivityItem[] = [
    ...(recentRuns.data?.executions ?? []).map((execution) => ({ kind: 'execution' as const, at: execution.finishedAt ?? execution.createdAt, execution })),
    ...latest.map((checkpoint) => ({ kind: 'checkpoint' as const, at: checkpoint.createdAt, checkpoint })),
  ].sort((a, b) => Date.parse(b.at) - Date.parse(a.at)).slice(0, 8)
  const activityReady = checkpointsReady && !recentRuns.isPending

  const q = filter.trim().toLowerCase()
  const shown = (repos.data ?? [])
    .filter((repo) => visibility === 'all' || repo.privateRepo === (visibility === 'private'))
    .filter((repo) => !q || repo.name.toLowerCase().includes(q) || repo.key.toLowerCase().includes(q) || (repo.description ?? '').toLowerCase().includes(q))
    .sort((a, b) => (sort === 'activity' ? updated(b) - updated(a) : 0) || a.name.localeCompare(b.name))

  return (
    <>
      <PageHeader
        title="Dashboard"
        subtitle="What is running now, recent AI work, and your repositories"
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
        <Stat icon={Cpu} label="Devices online" href="/devices" value={runners.isPending ? undefined : runners.isError ? '—' : `${online} / ${devices.length}`}
          meta={runners.isError ? (runtimeOff ? 'Runners are off on this server' : 'Unavailable') : devices.length === 0 ? 'No devices registered' : `${devices.filter((runner) => runner.status === 'paused').length} paused`} />
        <Stat icon={BoxIcon} label="Open workspaces" href="/workspaces" value={openWorkspaces.isPending ? undefined : openWorkspaces.isError ? '—' : openWorkspaces.data.workspaces.length + (openWorkspaces.data.nextBefore ? '+' : '')} />
        <Stat icon={SquareTerminal} label="Running now" href="/executions" value={running.isPending ? undefined : running.isError ? '—' : running.data.executions.length + (running.data.nextBefore ? '+' : '')}
          meta={running.data && (running.data.executions.length ? 'Refreshing every 5 s' : 'No commands running')} />
      </div>

      {!runtimeOff && (
        <div className="grid-2 section">
          <section className="panel" aria-labelledby="running-title">
            <header className="panel-header">
              <h2 id="running-title" className="panel-title"><SquareTerminal size={15} aria-hidden /> Running executions</h2>
              <Link className="link-quiet" href="/executions">All <ArrowRight size={13} aria-hidden /></Link>
            </header>
            {running.isPending ? <div className="panel-body"><Skeleton label="Loading executions" /></div> : running.isError ? <p className="empty-note">{(running.error as Error).message}</p>
              : running.data.executions.length === 0 ? <p className="empty-note">Nothing is running. Commands appear here while an AI client runs them.</p> : (
                <ul className="row-list">
                  {running.data.executions.map((execution) => (
                    <li key={execution.id}>
                      <Link className="row-item" href={executionUrl(execution.repository!, execution.id)} prefetch={false}>
                        <div className="grow">
                          <div className="row-title"><span className="mono" title={execution.command}>{execution.command}</span></div>
                          <div className="row-meta"><span>{repoName(execution.repository!)}</span><span>started {timeAgo(execution.createdAt)}</span></div>
                        </div>
                        <ExecutionState execution={execution} />
                      </Link>
                    </li>
                  ))}
                </ul>
              )}
          </section>
          <section className="panel" aria-labelledby="workspaces-title">
            <header className="panel-header">
              <h2 id="workspaces-title" className="panel-title"><BoxIcon size={15} aria-hidden /> Open workspaces</h2>
              <Link className="link-quiet" href="/workspaces">All <ArrowRight size={13} aria-hidden /></Link>
            </header>
            {openWorkspaces.isPending ? <div className="panel-body"><Skeleton label="Loading workspaces" /></div> : openWorkspaces.isError ? <p className="empty-note">{(openWorkspaces.error as Error).message}</p>
              : openWorkspaces.data.workspaces.length === 0 ? <p className="empty-note">No open workspaces. AI clients create them on your devices.</p> : (
                <ul className="row-list">
                  {openWorkspaces.data.workspaces.map((workspace) => (
                    <li key={workspace.id}>
                      <Link className="row-item" href={workspaceUrl(workspace.repository!, workspace.id)} prefetch={false}>
                        <div className="grow">
                          <div className="row-title"><span>{workspaceTitle(workspace)}</span><span className="chip">{workspace.backend === 'native' ? 'Native' : 'Sandbox'}</span></div>
                          <div className="row-meta"><span>{repoName(workspace.repository!)}</span><span>{workspace.runner.name}</span><span>expires {timeAgo(workspace.expiresAt)}</span></div>
                        </div>
                        <WorkspaceState workspace={workspace} />
                      </Link>
                    </li>
                  ))}
                </ul>
              )}
          </section>
        </div>
      )}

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
          <section className="panel" aria-labelledby="activity-title">
            <header className="panel-header">
              <h2 id="activity-title" className="panel-title"><Activity size={15} aria-hidden /> Recent development activity</h2>
            </header>
            {!activityReady ? <div className="panel-body"><Skeleton label="Loading activity" /></div> : activity.length === 0 ? (
              <p className="empty-note"><strong>No activity yet</strong>Finished commands and saved checkpoints appear here.</p>
            ) : (
              <ul className="row-list">
                {activity.map((item) => item.kind === 'execution' ? (
                  <li key={`e-${item.execution.id}`}>
                    <Link className="row-item" href={executionUrl(item.execution.repository!, item.execution.id)} prefetch={false}>
                      <span className="mark"><SquareTerminal size={14} aria-hidden /></span>
                      <div className="grow">
                        <div className="row-title"><span className="mono" title={item.execution.command}>{item.execution.command}</span></div>
                        <div className="row-meta"><ExecutionState execution={item.execution} /><span>{duration(item.execution.durationMs)}</span><span>{repoName(item.execution.repository!)}</span><time dateTime={item.at} title={fullDate(item.at)}>{timeAgo(item.at)}</time></div>
                      </div>
                    </Link>
                  </li>
                ) : (
                  <li key={`c-${item.checkpoint.repo.key}-${item.checkpoint.id}`}>
                    <Link className="row-item" href={tasksUrl(item.checkpoint.repo.key, item.checkpoint.taskRef)} prefetch={false}>
                      <span className="mark mark--accent"><History size={14} aria-hidden /></span>
                      <div className="grow">
                        <div className="row-title"><span>Checkpoint <span className="mono">{item.checkpoint.taskRef}</span></span><span className="chip chip--mono">v{item.checkpoint.version}</span></div>
                        {item.checkpoint.summary.nextAction && <p className="row-meta"><span className="truncate">Next: {item.checkpoint.summary.nextAction}</span></p>}
                        <div className="row-meta"><span>{item.checkpoint.author.agent ?? 'AI client'}</span><span>{item.checkpoint.repo.name}</span><time dateTime={item.at} title={fullDate(item.at)}>{timeAgo(item.at)}</time></div>
                      </div>
                    </Link>
                  </li>
                ))}
              </ul>
            )}
            {activityReady && <footer className="panel-footer">Your commands, and your checkpoints {scope}</footer>}
          </section>

          <Collapsible title={<><Cpu size={15} aria-hidden /> Devices</>} meta={devices.length > 0 && `${online} online`}>
            {runners.isPending ? <div className="panel-body"><Skeleton label="Loading devices" /></div> : runners.isError ? (
              runtimeOff ? <RuntimeOff /> : <p className="empty-note">{(runners.error as Error).message}</p>
            ) : devices.length === 0 ? (
              <p className="empty-note"><strong>No devices yet</strong>Register this computer with <code className="mono">fr agent setup</code> to run workspaces on it.</p>
            ) : (
              <ul className="row-list">
                {devices.slice(0, 6).map((runner) => (
                  <li key={runner.id}><Link className="row-item" href={`/devices/${encodeURIComponent(runner.id)}`}>
                    <span className="mark"><Cpu size={15} aria-hidden /></span>
                    <div className="grow">
                      <div className="row-title"><span>{runner.name}</span><span className="chip">{runner.kind === 'native' ? 'Native' : 'Sandbox'}</span></div>
                      <div className="row-meta">
                        {runner.host && <span className="truncate">{runner.host}</span>}
                        {runner.version && <span className="mono">v{runner.version}</span>}
                        <span>{runner.connected ? 'Connected now' : runner.lastSeenAt ? `Seen ${timeAgo(runner.lastSeenAt)}` : 'Never connected'}</span>
                      </div>
                    </div>
                    <StatusDot tone={runnerTones[runner.status][0]}>{runnerTones[runner.status][1]}</StatusDot>
                  </Link></li>
                ))}
              </ul>
            )}
            {devices.length > 0 && <footer className="panel-footer"><Link href="/devices">Manage devices</Link></footer>}
          </Collapsible>
        </div>
      </div>
      {creating && <NewRepositoryDialog onClose={() => setCreating(false)} />}
    </>
  )
}
