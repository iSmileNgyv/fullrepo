'use client'

import { repoHome } from '../../lib/refs'
import { useState } from 'react'
import Link from 'next/link'
import * as Dialog from '@radix-ui/react-dialog'
import { toast } from 'sonner'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Cpu, Pause, Play, Plus, Search, Trash2 } from 'lucide-react'
import { api } from '../../lib/api'
import type { Runner } from '../../lib/api'
import { fullDate, timeAgo } from '../../lib/format'
import { CopyButton, ErrorBox, PageHeader, Skeleton, Stat, StatusDot, input } from '../../components/ui'
import { RuntimeOff, hostLabel, runnerTones, runtimeUnavailable } from '../../components/runtimeParts'
import { useSelf } from '../../lib/queries'

function RevokeDialog({ runner, onClose }: { runner: Runner; onClose: () => void }) {
  const client = useQueryClient()
  const revoke = useMutation({
    mutationFn: () => api.revokeRunner(runner.id),
    onSuccess: () => {
      toast.success(`${runner.name} was revoked`)
      void client.invalidateQueries({ queryKey: ['runners'] })
      onClose()
    },
  })
  return (
    <Dialog.Root open onOpenChange={(open) => { if (!open) onClose() }}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="form-dialog p-5">
          <Dialog.Title className="text-base font-semibold">Revoke {runner.name}?</Dialog.Title>
          <Dialog.Description className="mt-2 text-sm text-muted">
            The device can no longer connect. Running executions on it are marked lost. Registering it again needs a new setup.
          </Dialog.Description>
          {revoke.isError && <ErrorBox error={revoke.error} />}
          <div className="mt-4 flex justify-end gap-2">
            <button type="button" className="button" onClick={onClose}>Cancel</button>
            <button type="button" className="button button--danger" disabled={revoke.isPending} onClick={() => revoke.mutate()}>Revoke device</button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  )
}

/** A one-time token (15 minutes) for registering a device without the browser sign-in, e.g. a server. */
function AddDeviceDialog({ onClose }: { onClose: () => void }) {
  const repos = useQuery({ queryKey: ['repositories'], queryFn: api.repositories })
  const [name, setName] = useState('')
  const [chosen, setChosen] = useState<string[]>([])
  const create = useMutation({ mutationFn: () => api.createEnrollment({ name: name.trim(), repositories: chosen }) })
  const origin = typeof window === 'undefined' ? '' : window.location.origin
  const token = create.data?.enrollToken
  const native = token && `FULLREPO_ENROLL_TOKEN=${token} fr agent setup --server ${origin} --name "${create.data!.name}"`
  const sandbox = token && `FULLREPO_RUNNER_TOKEN=${token} fullrepo-runner enroll --hub ${origin}`
  return (
    <Dialog.Root open onOpenChange={(open) => { if (!open) onClose() }}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="form-dialog p-5" style={{ maxWidth: 560 }}>
          <Dialog.Title className="text-base font-semibold">Add a device</Dialog.Title>
          <Dialog.Description className="mt-1 text-sm text-muted">
            On your own computer, <code className="mono">fr agent setup</code> signs you in through the browser and needs no token. Use a token for servers and machines without a browser.
          </Dialog.Description>
          {!token ? (
            <form className="mt-4 stack" style={{ gap: 12 }} onSubmit={(event) => { event.preventDefault(); create.mutate() }}>
              <label className="block text-sm"><span className="mb-1 block font-medium">Device name</span>
                <input className={input} value={name} onChange={(event) => setName(event.target.value)} required maxLength={100} placeholder="build-linux-02" autoFocus /></label>
              <fieldset className="device-repo-choices"><legend className="mb-1 text-sm font-medium">Repositories it may run</legend>
                {(repos.data ?? []).map((repo) => (
                  <label key={repo.key}><input type="checkbox" checked={chosen.includes(repo.key)}
                    onChange={(event) => setChosen((list) => event.target.checked ? [...list, repo.key] : list.filter((key) => key !== repo.key))} />
                    <span>{repo.name}</span><small className="mono">{repo.key}</small></label>
                ))}
              </fieldset>
              {create.isError && <ErrorBox error={create.error} />}
              <div className="flex justify-end gap-2">
                <button type="button" className="button" onClick={onClose}>Cancel</button>
                <button type="submit" className="button button--primary" disabled={create.isPending || !name.trim() || chosen.length === 0}>Create token</button>
              </div>
            </form>
          ) : (
            <div className="mt-4 stack" style={{ gap: 12 }}>
              <p className="text-sm">The token works once and expires <time dateTime={create.data!.expiresAt}>{timeAgo(create.data!.expiresAt)}</time>. It is not shown again.</p>
              {[{ label: 'Native agent (fr)', command: native! }, { label: 'Sandbox runner', command: sandbox! }].map(({ label, command }) => (
                <div key={label}>
                  <div className="mb-1 flex items-center justify-between text-[12.5px] font-medium">{label}<CopyButton text={command} label={`Copy ${label} command`} /></div>
                  <pre className="prompt-box rounded-md">{command}</pre>
                </div>
              ))}
              <div className="flex justify-end"><button type="button" className="button button--primary" onClick={onClose}>Done</button></div>
            </div>
          )}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  )
}

export default function DevicesPage() {
  const runners = useQuery({ queryKey: ['runners'], queryFn: api.runners, retry: false })
  const self = useSelf()
  const client = useQueryClient()
  const [query, setQuery] = useState('')
  const [revoking, setRevoking] = useState<Runner | null>(null)
  const [adding, setAdding] = useState(false)
  const toggle = useMutation({
    mutationFn: ({ runner, action }: { runner: Runner; action: 'pause' | 'resume' }) => api.runnerAction(runner.id, action),
    onSuccess: (_, { runner, action }) => {
      toast.success(`${runner.name} ${action === 'pause' ? 'paused' : 'resumed'}`)
      void client.invalidateQueries({ queryKey: ['runners'] })
    },
    onError: (error) => toast.error((error as Error).message),
  })
  // Pausing and revoking are refused to AI tokens by the server; a person signed in on the web is a human actor.
  const human = self.data !== undefined
  const devices = runners.data?.runners ?? []
  const q = query.trim().toLowerCase()
  const shown = devices.filter((runner) => !q || [runner.name, hostLabel(runner.host), ...(runner.repositories ?? [])].some((text) => text.toLowerCase().includes(q)))

  return (
    <>
      <PageHeader title="Devices" subtitle="Computers and servers registered to run workspaces for you, with the repositories each may run"
        actions={!runtimeUnavailable(runners.error) && <button type="button" className="button button--primary" onClick={() => setAdding(true)}><Plus size={15} aria-hidden /> Add device</button>} />
      {runners.isPending ? <Skeleton label="Loading devices" /> : runners.isError ? (
        runtimeUnavailable(runners.error) ? <div className="panel"><RuntimeOff /></div> : <ErrorBox error={runners.error} />
      ) : (
        <>
          <div className="stat-strip" aria-label="Devices summary">
            <Stat icon={Cpu} label="Registered" value={devices.length} />
            <Stat label="Online" value={devices.filter((runner) => runner.status === 'online').length} />
            <Stat label="Paused" value={devices.filter((runner) => runner.status === 'paused').length} />
            <Stat label="Need an update" value={devices.filter((runner) => runner.status === 'unsupported').length} />
          </div>
          <section className="section" aria-label="Devices">
            <div className="toolbar">
              <label className="toolbar-search">
                <Search size={15} aria-hidden />
                <input placeholder="Search name, host or repository…" value={query} onChange={(event) => setQuery(event.target.value)} aria-label="Search devices" />
              </label>
            </div>
            <div className="dt-wrap">
              <table className="dt">
                <thead>
                  <tr>
                    <th scope="col">Device</th>
                    <th scope="col">Status</th>
                    <th scope="col" className="hide-sm">Kind</th>
                    <th scope="col" className="hide-sm hide-md">Repositories</th>
                    <th scope="col" className="hide-sm">Version</th>
                    <th scope="col" className="num hide-sm">Last seen</th>
                    <th scope="col" className="shrink"><span className="sr-only">Actions</span></th>
                  </tr>
                </thead>
                <tbody>
                  {shown.length === 0 ? (
                    <tr><td colSpan={7} className="empty-note">
                      {devices.length === 0
                        ? <><strong>No devices yet</strong>Register this computer with <code className="mono">fr agent setup</code>.</>
                        : 'No devices match this search.'}
                    </td></tr>
                  ) : shown.map((runner) => {
                    const [tone, label] = runnerTones[runner.status]
                    return (
                      <tr key={runner.id}>
                        <td className="fill">
                          <Link className="dt-primary" href={`/devices/${encodeURIComponent(runner.id)}`}>
                            <span className="mark"><Cpu size={15} aria-hidden /></span>
                            <span className="min-w-0"><strong>{runner.name}</strong><small>{hostLabel(runner.host) || runner.id}{runner.isolation.engine && ` · ${runner.isolation.engine}`}{runner.isolation.network && `, network ${runner.isolation.network}`}</small></span>
                          </Link>
                        </td>
                        <td><StatusDot tone={tone}>{label}</StatusDot></td>
                        <td className="hide-sm">
                          <span className="chip" title={runner.isolation.network ? `Network: ${runner.isolation.network}` : undefined}>{runner.kind === 'native' ? 'Native' : 'Sandbox'}</span>
                        </td>
                        <td className="hide-sm hide-md">
                          <span className="flex flex-wrap gap-1">
                            {(runner.repositories ?? []).slice(0, 4).map((repo) => (
                              <Link key={repo} className="chip chip--mono" href={repoHome(repo)}>{repo}</Link>
                            ))}
                            {(runner.repositories?.length ?? 0) > 4 && <span className="chip">+{runner.repositories!.length - 4}</span>}
                          </span>
                        </td>
                        <td className="hide-sm mono text-muted">{runner.version ? `v${runner.version}` : '—'}</td>
                        <td className="num hide-sm text-muted">
                          {runner.connected ? 'Now' : runner.lastSeenAt ? <time dateTime={runner.lastSeenAt} title={fullDate(runner.lastSeenAt)}>{timeAgo(runner.lastSeenAt)}</time> : 'Never'}
                        </td>
                        <td className="shrink">
                          {human && (
                            <span className="flex gap-1">
                              {runner.status === 'paused' ? (
                                <button type="button" className="button button--sm" disabled={toggle.isPending} onClick={() => toggle.mutate({ runner, action: 'resume' })} aria-label={`Resume ${runner.name}`}><Play size={13} aria-hidden /> Resume</button>
                              ) : (
                                <button type="button" className="button button--sm" disabled={toggle.isPending} onClick={() => toggle.mutate({ runner, action: 'pause' })} aria-label={`Pause ${runner.name}`}><Pause size={13} aria-hidden /> Pause</button>
                              )}
                              <button type="button" className="button button--sm button--ghost" onClick={() => setRevoking(runner)} aria-label={`Revoke ${runner.name}`} title="Revoke"><Trash2 size={13} aria-hidden /></button>
                            </span>
                          )}
                        </td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
          </section>
        </>
      )}
      {adding && <AddDeviceDialog onClose={() => { setAdding(false); void client.invalidateQueries({ queryKey: ['runners'] }) }} />}
      {revoking && <RevokeDialog runner={revoking} onClose={() => setRevoking(null)} />}
    </>
  )
}
