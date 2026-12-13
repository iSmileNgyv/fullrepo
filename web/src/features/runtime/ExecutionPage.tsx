'use client'

import Link from 'next/link'
import { useParams } from 'next/navigation'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { Ban } from 'lucide-react'
import { api } from '../../lib/api'
import { fullDate, timeAgo } from '../../lib/format'
import { useRepoCtx } from '../../components/RepoLayout'
import { ErrorBox, PageHeader, Skeleton } from '../../components/ui'
import { TerminalStudio } from '../../components/TerminalStudio'
import { ExecutionState, duration, workspaceUrl } from '../../components/runtimeParts'

export default function ExecutionPage() {
  const { key: repo, perms } = useRepoCtx()
  const { id } = useParams<{ id: string }>()
  const client = useQueryClient()
  const execution = useQuery({
    queryKey: ['execution', repo, id],
    queryFn: () => api.execution(repo, id),
    refetchInterval: (query) => query.state.data?.status === 'running' ? 3000 : false,
  })
  const running = execution.data?.status === 'running'
  const cancel = useMutation({
    mutationFn: () => api.cancelExecution(repo, id),
    onSuccess: () => { toast.success('Cancellation requested'); void client.invalidateQueries({ queryKey: ['execution', repo, id] }) },
    onError: (error) => toast.error((error as Error).message),
  })

  if (execution.isPending) return <Skeleton label="Loading execution" />
  if (execution.isError) return <ErrorBox error={execution.error} />
  const e = execution.data

  return (
    <>
      <PageHeader
        eyebrow={<><Link className="link-quiet" href={`/${encodeURIComponent(repo)}/executions`}>Executions</Link><span className="text-hint">/</span><span className="mono">{e.id}</span></>}
        title={<span className="mono block truncate" style={{ fontSize: 'clamp(17px, 2.2vw, 22px)' }} title={e.command}>{e.command}</span>}
        subtitle={<ExecutionState execution={e} />}
        actions={running && perms?.permissions.canPush && (
          <button type="button" className="button" disabled={cancel.isPending || e.cancelRequested} onClick={() => cancel.mutate()}>
            <Ban size={15} aria-hidden /> {e.cancelRequested ? 'Cancelling…' : 'Cancel'}
          </button>
        )}
      />
      <div className="split">
        <TerminalStudio repo={repo} execution={e} canInput={perms?.permissions.canPush === true} />
        <aside className="panel" aria-label="Execution facts">
          <div className="panel-body">
            <dl className="kv">
              <dt>Workspace</dt><dd><Link className="mono" href={workspaceUrl(repo, e.workspaceId)}>{e.workspaceId}</Link></dd>
              <dt>Started</dt><dd><time dateTime={e.createdAt} title={fullDate(e.createdAt)}>{timeAgo(e.createdAt)}</time></dd>
              {e.finishedAt && <><dt>Finished</dt><dd><time dateTime={e.finishedAt} title={fullDate(e.finishedAt)}>{timeAgo(e.finishedAt)}</time></dd></>}
              <dt>Duration</dt><dd>{running ? 'Running' : duration(e.durationMs)}</dd>
              <dt>Exit code</dt><dd className="mono">{e.exitCode ?? '—'}</dd>
              {e.workingDirectory && <><dt>Directory</dt><dd className="mono">{e.workingDirectory}</dd></>}
              <dt>Network</dt><dd>{e.network}</dd>
              {e.envNames && e.envNames.length > 0 && <><dt>Environment</dt><dd className="mono">{e.envNames.join(', ')}</dd></>}
              <dt>Terminal</dt><dd>{e.pty ? 'Yes (takes input)' : 'No'}</dd>
              {e.recovered && <><dt>Recovered</dt><dd>After a device reconnect</dd></>}
              {e.error && <><dt>Error</dt><dd className="text-bad">{e.error}</dd></>}
            </dl>
            <p className="checkpoint-provenance mt-4">Values of environment variables are never stored; only their names are shown.</p>
          </div>
        </aside>
      </div>
    </>
  )
}
