'use client'

import { useEffect, useRef, useState } from 'react'
import Link from 'next/link'
import { useParams } from 'next/navigation'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { Ban, SquareTerminal } from 'lucide-react'
import { api } from '../../lib/api'
import type { ExecutionLogs } from '../../lib/api'
import { fullDate, timeAgo } from '../../lib/format'
import { useRepoCtx } from '../../components/RepoLayout'
import { CopyButton, ErrorBox, PageHeader, Skeleton } from '../../components/ui'
import { ExecutionState, bytes, duration, workspaceUrl } from '../../components/runtimeParts'

type Entry = ExecutionLogs['entries'][number]
type Stream = 'all' | 'stdout' | 'stderr'

/** Reads the stored log in pages of 20 entries, and keeps reading while the command runs. */
function useLog(repo: string, id: string, running: boolean) {
  const [entries, setEntries] = useState<Entry[]>([])
  const [error, setError] = useState<unknown>(null)
  const [done, setDone] = useState(false)
  const after = useRef(0)
  const busy = useRef(false)
  useEffect(() => {
    let stopped = false
    async function pull() {
      if (busy.current) return
      busy.current = true
      try {
        for (let page = 0; page < 50 && !stopped; page += 1) {
          const answer = await api.executionLogs(repo, id, { after: after.current, limit: 20 })
          if (stopped) return
          if (answer.entries.length) setEntries((list) => [...list, ...answer.entries])
          after.current = answer.nextAfter ?? after.current
          if (answer.nextAfter === null || answer.entries.length === 0) break
        }
        setDone(true)
      } catch (caught) {
        if (!stopped) setError(caught)
      } finally {
        busy.current = false
      }
    }
    void pull()
    const timer = running ? setInterval(() => void pull(), 2500) : undefined
    return () => { stopped = true; if (timer) clearInterval(timer) }
  }, [repo, id, running])
  return { entries, error, done }
}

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
  const log = useLog(repo, id, running)
  const [stream, setStream] = useState<Stream>('all')
  const [follow, setFollow] = useState(true)
  const view = useRef<HTMLPreElement>(null)
  useEffect(() => {
    if (follow && view.current) view.current.scrollTop = view.current.scrollHeight
  }, [log.entries.length, follow])
  const cancel = useMutation({
    mutationFn: () => api.cancelExecution(repo, id),
    onSuccess: () => { toast.success('Cancellation requested'); void client.invalidateQueries({ queryKey: ['execution', repo, id] }) },
    onError: (error) => toast.error((error as Error).message),
  })

  if (execution.isPending) return <Skeleton label="Loading execution" />
  if (execution.isError) return <ErrorBox error={execution.error} />
  const e = execution.data
  const shown = log.entries.filter((entry) => stream === 'all' || entry.stream === stream)
  const text = shown.map((entry) => entry.text).join('')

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
        <section className="panel min-w-0" aria-labelledby="output-title">
          <header className="panel-header">
            <h2 id="output-title" className="panel-title"><SquareTerminal size={15} aria-hidden /> Output</h2>
            <span className="flex items-center gap-2">
              <span className="segmented" role="group" aria-label="Stream">
                {(['all', 'stdout', 'stderr'] as const).map((item) => (
                  <button key={item} type="button" aria-pressed={stream === item} onClick={() => setStream(item)}>{item === 'all' ? 'All' : item}</button>
                ))}
              </span>
              {text && <CopyButton text={text} label="Copy output" />}
            </span>
          </header>
          <pre ref={view} className="terminal" tabIndex={0} aria-label="Command output" aria-live={running ? 'polite' : undefined}
            onScroll={(event) => {
              const el = event.currentTarget
              setFollow(el.scrollHeight - el.scrollTop - el.clientHeight < 24)
            }}>
            {shown.length === 0
              ? <span className="text-hint">{log.done || log.error ? (e.outputOnDevice ? 'The output stays on the device.' : 'No output.') : 'Reading output…'}</span>
              : shown.map((entry) => <span key={entry.seq} className={entry.stream === 'stderr' ? 'terminal-err' : undefined}>{entry.text}</span>)}
          </pre>
          <footer className="panel-footer flex flex-wrap gap-x-4 gap-y-1">
            <span>{log.entries.length} log entries · {bytes(e.logBytes)}</span>
            {e.logTruncated && <span className="text-warn">The stored log was truncated</span>}
            {running && <span>{follow ? 'Following new output' : 'Scroll to the end to follow'}</span>}
          </footer>
          {log.error !== null && <div className="panel-body"><ErrorBox error={log.error} /></div>}
        </section>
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
