'use client'

import Link from 'next/link'
import { useState } from 'react'
import { useParams } from 'next/navigation'
import * as Dialog from '@radix-ui/react-dialog'
import { toast } from 'sonner'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Box as BoxIcon, FileDiff, Globe2, Power, SquareTerminal } from 'lucide-react'
import { WorkspaceFiles } from './WorkspaceFiles'
import { api, ApiError } from '../../lib/api'
import { fullDate, shortId, timeAgo } from '../../lib/format'
import { commitUrl, treeUrl } from '../../lib/refs'
import { useRepoCtx } from '../../components/RepoLayout'
import { ErrorBox, PageHeader, Skeleton } from '../../components/ui'
import { Collapsible, ExecutionState, WorkspaceState, duration, executionUrl, workspaceTitle, workspaceUrl } from '../../components/runtimeParts'

const changeTone: Record<string, string> = { added: 'chip--good', modified: 'chip--accent', deleted: 'chip--bad' }

export default function WorkspacePage() {
  const { key: repo } = useRepoCtx()
  const { id } = useParams<{ id: string }>()
  const workspace = useQuery({ queryKey: ['workspace', repo, id], queryFn: () => api.workspace(repo, id) })
  const ready = workspace.data?.status === 'ready' && workspace.data.runner.status === 'online'
  const changes = useQuery({
    queryKey: ['workspace-changes', repo, id],
    queryFn: () => api.workspaceChanges(repo, id),
    enabled: ready,
    retry: false,
  })

  const client = useQueryClient()
  const [ending, setEnding] = useState(false)
  const end = useMutation({
    mutationFn: () => api.destroyWorkspace(repo, id),
    onSuccess: () => {
      toast.success('The workspace is being removed')
      setEnding(false)
      for (const queryKey of [['workspace', repo, id], ['workspaces']]) void client.invalidateQueries({ queryKey })
    },
  })

  if (workspace.isPending) return <Skeleton label="Loading workspace" />
  if (workspace.isError) return <ErrorBox error={workspace.error} />
  const w = workspace.data
  const executions = w.executions ?? []

  return (
    <>
      <PageHeader
        eyebrow={<><Link className="link-quiet" href={`/${encodeURIComponent(repo)}/workspaces`}>Workspaces</Link><span className="text-hint">/</span><span className="mono">{w.id}</span></>}
        title={workspaceTitle(w)}
        subtitle={<span className="flex flex-wrap items-center gap-3"><WorkspaceState workspace={w} /><span className="chip">{w.backend === 'native' ? 'Native' : 'Sandbox'}</span><span className="text-muted">on {w.runner.name}</span></span>}
        actions={<>
          {w.backend === 'native' && <Link className="button" href={`${workspaceUrl(repo, w.id)}/browser`}><Globe2 size={15} aria-hidden /> Browser Studio</Link>}
          <Link className="button" href={`/${encodeURIComponent(repo)}/executions?workspace=${encodeURIComponent(w.id)}`}><SquareTerminal size={15} aria-hidden /> All executions</Link>
          {['creating', 'ready', 'failed'].includes(w.status) && <button type="button" className="button" onClick={() => setEnding(true)}><Power size={15} aria-hidden /> End workspace</button>}
        </>}
      />
      <div className="split">
        <div className="stack">
          <section className="panel" aria-labelledby="runs-title">
            <header className="panel-header">
              <h2 id="runs-title" className="panel-title"><SquareTerminal size={15} aria-hidden /> Latest executions</h2>
              <span className="section-note">{executions.length} shown</span>
            </header>
            {executions.length === 0 ? <p className="empty-note">No commands have run here yet.</p> : (
              <ul className="row-list">
                {executions.map((execution) => (
                  <li key={execution.id}>
                    <Link className="row-item" href={executionUrl(repo, execution.id)} prefetch={false}>
                      <div className="grow">
                        <div className="row-title"><span className="mono" title={execution.command}>{execution.command}</span></div>
                        <div className="row-meta">
                          <span className="mono">{execution.id}</span>
                          <span>{execution.status === 'running' ? 'running' : duration(execution.durationMs)}</span>
                          <time dateTime={execution.createdAt} title={fullDate(execution.createdAt)}>{timeAgo(execution.createdAt)}</time>
                        </div>
                      </div>
                      <ExecutionState execution={execution} />
                    </Link>
                  </li>
                ))}
              </ul>
            )}
          </section>
          <WorkspaceFiles repo={repo} id={w.id} ready={ready} />
          <Collapsible title={<><FileDiff size={15} aria-hidden /> Changed files</>}
            meta={changes.data && `${changes.data.counts.added} added · ${changes.data.counts.modified} modified · ${changes.data.counts.deleted} deleted`}>
            {!ready ? (
              <p className="empty-note">Changes are read from the device while the workspace is ready and its device online.</p>
            ) : changes.isPending ? <div className="panel-body"><Skeleton label="Reading changes" /></div> : changes.isError ? (
              <p className="empty-note">{changes.error instanceof ApiError ? changes.error.message : 'The changes could not be read.'}</p>
            ) : changes.data.changes.length === 0 ? <p className="empty-note">No changes against the source commit.</p> : (
              <ul className="row-list">
                {changes.data.changes.map((change) => (
                  <li key={change.path} className="row-item" style={{ minHeight: 38 }}>
                    <span className={`chip ${changeTone[change.status] ?? ''}`}>{change.status}</span>
                    <code className="mono grow truncate" title={change.path}>{change.path}</code>
                  </li>
                ))}
                {changes.data.truncated && <li className="empty-note">More files changed than are listed.</li>}
              </ul>
            )}
          </Collapsible>
        </div>
        <aside className="panel" aria-label="Workspace facts">
          <header className="panel-header"><h2 className="panel-title"><BoxIcon size={15} aria-hidden /> Workspace</h2></header>
          <div className="panel-body">
            <dl className="kv">
              <dt>Device</dt><dd><Link href={`/devices/${encodeURIComponent(w.runner.id)}`}>{w.runner.name}</Link> <span className="text-muted">· {w.runner.status}</span></dd>
              <dt>Identifier</dt><dd className="mono">{w.id}</dd>
              <dt>Kind</dt><dd>{w.backend === 'native' ? 'Native' : 'Sandbox'}{w.project && ` · ${w.project}`}</dd>
              {w.source.branch && <><dt>Branch</dt><dd><Link className="mono" href={treeUrl(repo, w.source.branch)}>{w.source.branch}</Link></dd></>}
              {w.source.ref && w.source.ref !== w.source.branch && <><dt>Ref</dt><dd className="mono">{w.source.ref}</dd></>}
              {w.source.commit && <><dt>Source commit</dt><dd><Link className="mono" href={commitUrl(repo, w.source.commit)}>{shortId(w.source.commit)}</Link></dd></>}
              {typeof w.source.files === 'number' && <><dt>Files</dt><dd>{w.source.files}</dd></>}
              <dt>Network</dt><dd>{w.network}</dd>
              <dt>Created</dt><dd><time dateTime={w.createdAt} title={fullDate(w.createdAt)}>{timeAgo(w.createdAt)}</time></dd>
              <dt>Expires</dt><dd><time dateTime={w.expiresAt}>{fullDate(w.expiresAt)}</time></dd>
              {w.error && <><dt>Error</dt><dd className="text-bad">{w.error}</dd></>}
            </dl>
          </div>
        </aside>
      </div>
      {ending && (
        <Dialog.Root open onOpenChange={(open) => { if (!open) setEnding(false) }}>
          <Dialog.Portal>
            <Dialog.Overlay className="dialog-overlay" />
            <Dialog.Content className="form-dialog p-5">
              <Dialog.Title className="text-base font-semibold">End this workspace?</Dialog.Title>
              <Dialog.Description className="mt-2 text-sm text-muted">
                {w.backend === 'native'
                  ? 'The session ends and what runs in it stops. Files in the shared project folder stay on the device.'
                  : 'The sandbox and its uncommitted changes are removed. Commit what you need first.'}
              </Dialog.Description>
              {end.isError && <ErrorBox error={end.error} />}
              <div className="mt-4 flex justify-end gap-2">
                <button type="button" className="button" onClick={() => setEnding(false)}>Cancel</button>
                <button type="button" className="button button--danger" disabled={end.isPending} onClick={() => end.mutate()}>End workspace</button>
              </div>
            </Dialog.Content>
          </Dialog.Portal>
        </Dialog.Root>
      )}
    </>
  )
}
