'use client'

import { useEffect, useRef, useState } from 'react'
import Link from 'next/link'
import { useParams } from 'next/navigation'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { Ban, CornerDownLeft, HardDriveDownload, Maximize2, Minimize2, SquareTerminal } from 'lucide-react'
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

/** Native terminal sessions take input while they run: a line, or a signal. */
function TerminalInput({ repo, id }: { repo: string; id: string }) {
  const [line, setLine] = useState('')
  const send = useMutation({
    mutationFn: (body: { data?: string; signal?: 'interrupt' | 'eof' | 'terminate' | 'kill' }) => api.sendExecutionInput(repo, id, body),
    onError: (error) => toast.error((error as Error).message),
  })
  return (
    <form className="terminal-input" onSubmit={(event) => { event.preventDefault(); send.mutate({ data: `${line}\n` }); setLine('') }}>
      <span className="mono text-hint" aria-hidden>$</span>
      <input value={line} onChange={(event) => setLine(event.target.value)} placeholder="Type input and press Enter" aria-label="Terminal input" autoComplete="off" spellCheck={false} />
      <button type="submit" className="button button--sm" disabled={send.isPending}><CornerDownLeft size={13} aria-hidden /> Send</button>
      <button type="button" className="button button--sm" disabled={send.isPending} onClick={() => send.mutate({ signal: 'interrupt' })} title="Interrupt (Ctrl-C)">Ctrl-C</button>
      <button type="button" className="button button--sm" disabled={send.isPending} onClick={() => send.mutate({ signal: 'eof' })} title="End of input (Ctrl-D)">Ctrl-D</button>
    </form>
  )
}

/** Native sessions keep the complete output on the device: read it in 256 KB pieces while the device is online. */
function useDeviceOutput(repo: string, id: string) {
  const [text, setText] = useState<Record<'stdout' | 'stderr', string>>({ stdout: '', stderr: '' })
  const [state, setState] = useState<{ offset: number; eof: boolean; size: number | null }>({ offset: 0, eof: false, size: null })
  const [stream, setStream] = useState<'stdout' | 'stderr'>('stdout')
  const read = useMutation({
    mutationFn: (from: number) => api.executionOutput(repo, id, { stream, offset: from, length: 256 * 1024 }),
    onSuccess: (answer) => {
      setText((current) => ({ ...current, [stream]: (answer.offset === 0 ? '' : current[stream]) + (answer.text ?? '') }))
      setState({ offset: answer.offset + answer.length, eof: answer.eof, size: answer.size })
    },
  })
  return {
    text: text[stream], stream, state, read,
    choose: (next: 'stdout' | 'stderr') => { setStream(next); setState({ offset: 0, eof: false, size: null }) },
  }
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
  const [full, setFull] = useState(false)
  const device = useDeviceOutput(repo, id)
  const [source, setSource] = useState<'log' | 'device'>('log')
  useEffect(() => {
    if (!full) return
    view.current?.focus()
    const close = (event: KeyboardEvent) => { if (event.key === 'Escape') setFull(false) }
    window.addEventListener('keydown', close)
    document.body.style.overflow = 'hidden'
    return () => { window.removeEventListener('keydown', close); document.body.style.overflow = '' }
  }, [full])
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
        <section className={`panel min-w-0 ${full ? 'panel--fullscreen' : ''}`} aria-labelledby="output-title" role={full ? 'dialog' : undefined} aria-modal={full || undefined}>
          <header className="panel-header">
            <h2 id="output-title" className="panel-title"><SquareTerminal size={15} aria-hidden /> Output{full && <span className="mono text-muted" style={{ fontWeight: 400 }}>{e.command}</span>}</h2>
            <span className="flex flex-wrap items-center gap-2">
              {e.outputOnDevice !== null && e.outputOnDevice !== undefined && (
                <span className="segmented" role="group" aria-label="Output source">
                  <button type="button" aria-pressed={source === 'log'} onClick={() => setSource('log')}>Stored log</button>
                  <button type="button" aria-pressed={source === 'device'} onClick={() => setSource('device')}>On device</button>
                </span>
              )}
              {source === 'log' ? (
                <span className="segmented" role="group" aria-label="Stream">
                  {(['all', 'stdout', 'stderr'] as const).map((item) => (
                    <button key={item} type="button" aria-pressed={stream === item} onClick={() => setStream(item)}>{item === 'all' ? 'All' : item}</button>
                  ))}
                </span>
              ) : (
                <span className="segmented" role="group" aria-label="Device stream">
                  {(['stdout', 'stderr'] as const).map((item) => (
                    <button key={item} type="button" aria-pressed={device.stream === item} onClick={() => device.choose(item)}>{item}</button>
                  ))}
                </span>
              )}
              {(source === 'log' ? text : device.text) && <CopyButton text={source === 'log' ? text : device.text} label="Copy output" />}
              <button type="button" className="button button--sm button--ghost" aria-pressed={full} onClick={() => setFull(!full)}
                aria-label={full ? 'Exit full screen (Esc)' : 'Show output full screen'} title={full ? 'Exit full screen (Esc)' : 'Full screen'}>
                {full ? <Minimize2 size={14} aria-hidden /> : <Maximize2 size={14} aria-hidden />}
              </button>
            </span>
          </header>
          {source === 'device' ? (
            <pre ref={view} className="terminal" tabIndex={0} aria-label="Output on the device">
              {device.text || <span className="text-hint">{device.read.isPending ? 'Reading from the device…' : device.read.isError ? (device.read.error as Error).message : 'Read the complete output kept on the device.'}</span>}
            </pre>
          ) : (
          <pre ref={view} className="terminal" tabIndex={0} aria-label="Command output" aria-live={running ? 'polite' : undefined}
            onScroll={(event) => {
              const el = event.currentTarget
              setFollow(el.scrollHeight - el.scrollTop - el.clientHeight < 24)
            }}>
            {shown.length === 0
              ? <span className="text-hint">{log.done || log.error ? (e.outputOnDevice ? 'The output stays on the device.' : 'No output.') : 'Reading output…'}</span>
              : shown.map((entry) => <span key={entry.seq} className={entry.stream === 'stderr' ? 'terminal-err' : undefined}>{entry.text}</span>)}
          </pre>
          )}
          {source === 'device' && (
            <div className="terminal-input">
              <HardDriveDownload size={14} className="text-muted" aria-hidden />
              <span className="grow text-[12.5px] text-muted">{device.state.size === null ? 'Not read yet' : `${bytes(device.state.offset)} of ${bytes(device.state.size)} read`}</span>
              <button type="button" className="button button--sm" disabled={device.read.isPending || device.state.eof}
                onClick={() => device.read.mutate(device.state.offset)}>{device.state.size === null ? 'Read from device' : device.state.eof ? 'All read' : 'Read more'}</button>
            </div>
          )}
          {source === 'log' && running && e.pty && perms?.permissions.canPush && <TerminalInput repo={repo} id={id} />}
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
