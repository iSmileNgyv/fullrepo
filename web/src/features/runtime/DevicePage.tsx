'use client'

import { repoHome } from '../../lib/refs'
import { useState } from 'react'
import Link from 'next/link'
import { useParams } from 'next/navigation'
import { toast } from 'sonner'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Box as BoxIcon, Check, Cpu, FolderGit2, Globe2, Minus, Pause, Play, SquareTerminal } from 'lucide-react'
import { api, ApiError } from '../../lib/api'
import type { Runner } from '../../lib/api'
import { fullDate, timeAgo } from '../../lib/format'
import { ErrorBox, PageHeader, Skeleton, StatusDot } from '../../components/ui'
import { RuntimeOff, WorkspaceState, runnerTones, runtimeUnavailable, useRepoNames, workspaceTitle, workspaceUrl } from '../../components/runtimeParts'

function Capability({ on, label }: { on: boolean; label: string }) {
  return (
    <span className={`capability ${on ? 'capability--on' : ''}`} title={`${label}: ${on ? 'allowed' : 'not allowed'}`}>
      {on ? <Check size={12} aria-hidden /> : <Minus size={12} aria-hidden />}{label}
    </span>
  )
}

/** The repositories this device may run: changeable by its owner signed in on the web (the server refuses tokens). */
function Repositories({ runner }: { runner: Runner }) {
  const client = useQueryClient()
  const name = useRepoNames()
  const repos = useQuery({ queryKey: ['repositories'], queryFn: api.repositories })
  const [editing, setEditing] = useState(false)
  const [chosen, setChosen] = useState<string[]>(runner.repositories ?? [])
  const save = useMutation({
    mutationFn: () => api.setRunnerRepositories(runner.id, chosen),
    onSuccess: () => {
      toast.success('Repositories saved')
      setEditing(false)
      void client.invalidateQueries({ queryKey: ['runners'] })
    },
  })
  const current = runner.repositories ?? []
  return (
    <section className="panel" aria-labelledby="device-repos">
      <header className="panel-header">
        <h2 id="device-repos" className="panel-title"><FolderGit2 size={15} aria-hidden /> Repositories it may run</h2>
        {!editing && <button type="button" className="button button--sm" onClick={() => { setChosen(current); setEditing(true) }}>Change</button>}
      </header>
      {editing ? (
        <form className="panel-body stack" style={{ gap: 12 }} onSubmit={(event) => { event.preventDefault(); save.mutate() }}>
          <fieldset className="device-repo-choices">
            <legend className="sr-only">Repositories</legend>
            {(repos.data ?? []).map((repo) => (
              <label key={repo.key}>
                <input type="checkbox" checked={chosen.includes(repo.key)}
                  onChange={(event) => setChosen((list) => event.target.checked ? [...list, repo.key] : list.filter((key) => key !== repo.key))} />
                <span>{repo.name}</span><small className="mono">{repo.key}</small>
              </label>
            ))}
          </fieldset>
          <p className="section-note">Adding a repository needs push permission on it. Workspaces of a removed repository are ended.</p>
          {save.isError && <ErrorBox error={save.error} />}
          <div className="flex justify-end gap-2">
            <button type="button" className="button" onClick={() => setEditing(false)}>Cancel</button>
            <button type="submit" className="button button--primary" disabled={save.isPending || chosen.length === 0 || chosen.length > 50}>Save</button>
          </div>
        </form>
      ) : current.length === 0 ? <p className="empty-note">No repositories.</p> : (
        <ul className="row-list">
          {current.map((key) => (
            <li key={key}><Link className="row-item" href={repoHome(key)}><div className="grow"><div className="row-title"><span>{name(key)}</span></div><div className="row-meta"><span className="mono">{key}</span></div></div></Link></li>
          ))}
        </ul>
      )}
    </section>
  )
}

export default function DevicePage() {
  const { id } = useParams<{ id: string }>()
  const client = useQueryClient()
  const name = useRepoNames()
  const runners = useQuery({ queryKey: ['runners'], queryFn: api.runners, retry: false })
  const workspaces = useQuery({ queryKey: ['workspaces', 'runner', id], queryFn: () => api.workspaces({ runnerId: id, limit: 20 }), retry: false })
  const toggle = useMutation({
    mutationFn: (action: 'pause' | 'resume') => api.runnerAction(id, action),
    onSuccess: () => void client.invalidateQueries({ queryKey: ['runners'] }),
    onError: (error) => toast.error((error as Error).message),
  })

  if (runners.isPending) return <Skeleton label="Loading device" />
  if (runners.isError) return runtimeUnavailable(runners.error) ? <div className="panel"><RuntimeOff /></div> : <ErrorBox error={runners.error} />
  const runner = runners.data.runners.find((item) => item.id === id)
  if (!runner) return <ErrorBox error={new ApiError(404, 'runner_not_found', 'Device not found, or it is not yours')} />
  const [tone, label] = runnerTones[runner.status]
  const native = runner.kind === 'native'

  return (
    <>
      <PageHeader
        eyebrow={<><Link className="link-quiet" href="/devices">Devices</Link><span className="text-hint">/</span><span className="mono">{runner.id}</span></>}
        title={runner.name}
        subtitle={<span className="flex flex-wrap items-center gap-3"><StatusDot tone={tone}>{label}</StatusDot><span className="chip">{native ? 'Native agent' : 'Sandbox runner'}</span>{runner.host && <span className="text-muted">{runner.host}</span>}</span>}
        actions={runner.status === 'paused'
          ? <button type="button" className="button" disabled={toggle.isPending} onClick={() => toggle.mutate('resume')}><Play size={14} aria-hidden /> Resume</button>
          : <button type="button" className="button" disabled={toggle.isPending} onClick={() => toggle.mutate('pause')}><Pause size={14} aria-hidden /> Pause</button>}
      />
      <div className="split">
        <div className="stack">
          {native && (
            <section className="panel" aria-labelledby="device-projects">
              <header className="panel-header">
                <h2 id="device-projects" className="panel-title"><FolderGit2 size={15} aria-hidden /> Shared projects</h2>
                <span className="section-note">{runner.projects.length} shared</span>
              </header>
              {runner.projects.length === 0 ? <p className="empty-note">No project folders are shared. Share one with <code className="mono">fr agent share</code> on the device.</p> : (
                <div className="dt-wrap" style={{ border: 0, borderRadius: 0 }}>
                  <table className="dt">
                    <thead><tr><th scope="col">Project</th><th scope="col">Repository</th><th scope="col">Allowed</th></tr></thead>
                    <tbody>
                      {runner.projects.map((project) => (
                        <tr key={project.name}>
                          <td><strong>{project.name}</strong></td>
                          <td>{project.repository ? <Link href={repoHome(project.repository)}>{name(project.repository)}</Link> : <span className="text-hint">—</span>}</td>
                          <td>
                            <span className="flex flex-wrap gap-1.5">
                              <Capability on label="Read files" />
                              <Capability on={project.write} label="Write files" />
                              <Capability on={project.exec} label="Run commands" />
                              <Capability on={project.pty} label="Terminal (PTY)" />
                              <Capability on={project.browser} label="Browser" />
                            </span>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </section>
          )}
          <section className="panel" aria-labelledby="device-workspaces">
            <header className="panel-header">
              <h2 id="device-workspaces" className="panel-title"><BoxIcon size={15} aria-hidden /> Workspaces on this device</h2>
              <Link className="link-quiet" href="/workspaces">All workspaces</Link>
            </header>
            {workspaces.isPending ? <div className="panel-body"><Skeleton label="Loading workspaces" /></div> : workspaces.isError ? <p className="empty-note">{(workspaces.error as Error).message}</p>
              : workspaces.data.workspaces.length === 0 ? <p className="empty-note">No workspaces have run here.</p> : (
                <ul className="row-list">
                  {workspaces.data.workspaces.map((workspace) => (
                    <li key={workspace.id}>
                      <Link className="row-item" href={workspaceUrl(workspace.repository!, workspace.id)}>
                        <div className="grow">
                          <div className="row-title"><span>{workspaceTitle(workspace)}</span></div>
                          <div className="row-meta"><span>{name(workspace.repository!)}</span><span className="mono">{workspace.id}</span><span>{timeAgo(workspace.createdAt)}</span></div>
                        </div>
                        <WorkspaceState workspace={workspace} />
                      </Link>
                    </li>
                  ))}
                </ul>
              )}
          </section>
          <Repositories key={(runner.repositories ?? []).join(',')} runner={runner} />
        </div>
        <aside className="panel" aria-label="Device facts">
          <header className="panel-header"><h2 className="panel-title"><Cpu size={15} aria-hidden /> Device</h2></header>
          <div className="panel-body stack" style={{ gap: 14 }}>
            <dl className="kv">
              <dt>Kind</dt><dd>{native ? 'Native agent: runs in shared folders on this computer' : 'Sandbox: isolated containers'}</dd>
              <dt>Agent version</dt><dd className="mono">{runner.version ? `v${runner.version}` : '—'}</dd>
              {runner.isolation.engine && <><dt>Engine</dt><dd>{runner.isolation.engine}</dd></>}
              {runner.isolation.runtime && <><dt>Runtime</dt><dd>{runner.isolation.runtime}</dd></>}
              {runner.isolation.network && <><dt>Network</dt><dd>{runner.isolation.network}</dd></>}
              {Array.isArray(runner.profiles) && runner.profiles.length > 0 && <><dt>Profiles</dt><dd className="mono">{(runner.profiles as string[]).join(', ')}</dd></>}
              <dt>Connected</dt><dd>{runner.connected ? 'Now' : runner.lastSeenAt ? <time dateTime={runner.lastSeenAt} title={fullDate(runner.lastSeenAt)}>Last seen {timeAgo(runner.lastSeenAt)}</time> : 'Never'}</dd>
              <dt>Registered</dt><dd><time dateTime={runner.createdAt} title={fullDate(runner.createdAt)}>{timeAgo(runner.createdAt)}</time></dd>
              {runner.keyRotatedAt && <><dt>Key rotated</dt><dd>{timeAgo(runner.keyRotatedAt)}</dd></>}
              {runner.pausedAt && <><dt>Paused</dt><dd>{timeAgo(runner.pausedAt)}</dd></>}
            </dl>
            {!native && (
              <div className="flex flex-wrap gap-1.5" aria-label="Capabilities">
                <Capability on label="Files" /><Capability on label="Commands" />
                <Capability on={false} label="Terminal (PTY)" /><Capability on={false} label="Browser" />
              </div>
            )}
            <p className="checkpoint-provenance"><SquareTerminal size={12} className="inline" aria-hidden /> Capabilities are what the device reported when it connected; sandboxes have no terminal input or browser. <Globe2 size={12} className="inline" aria-hidden /> Network access is set per device and per command.</p>
          </div>
        </aside>
      </div>
    </>
  )
}
