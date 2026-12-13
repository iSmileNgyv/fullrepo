'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import type { Terminal as XTerm } from '@xterm/xterm'
import '@xterm/xterm/css/xterm.css'
import { useMutation } from '@tanstack/react-query'
import { toast } from 'sonner'
import { ArrowDownToLine, CornerDownLeft, HardDriveDownload, Maximize2, Minimize2, RefreshCw, SquareTerminal } from 'lucide-react'
import { api } from '../lib/api'
import type { Execution, ExecutionLogs } from '../lib/api'
import { CopyButton, ErrorBox } from './ui'
import { bytes } from './runtimeParts'

type Entry = ExecutionLogs['entries'][number]
type Stream = 'all' | 'stdout' | 'stderr'
type Link = 'connecting' | 'live' | 'reconnecting' | 'ended'

/** The device's terminal is 120 columns wide (fixed on the device; the server has no resize). */
const PTY_COLUMNS = 120
const PAGE = 20
const CHUNK_PAGES = 25

/**
 * The stored log, read forward in pages of 20 entries. A finished command is read in chunks of 500
 * entries on request; a running one is polled every second, and polling backs off and retries after
 * an error (a device or network hiccup) until it reconnects or the user retries.
 */
function useLogStream(repo: string, id: string, running: boolean) {
  const [entries, setEntries] = useState<Entry[]>([])
  const [link, setLink] = useState<Link>('connecting')
  const [error, setError] = useState<unknown>(null)
  const [more, setMore] = useState(false)
  const after = useRef(0)
  const busy = useRef(false)
  const failures = useRef(0)
  const [attempt, setAttempt] = useState(0)

  const pull = useCallback(async (pages: number) => {
    if (busy.current) return
    busy.current = true
    try {
      let left = pages
      let next: number | null = null
      while (left > 0) {
        const answer = await api.executionLogs(repo, id, { after: after.current, limit: PAGE })
        if (answer.entries.length) setEntries((list) => [...list, ...answer.entries])
        next = answer.nextAfter
        after.current = answer.nextAfter ?? after.current
        left -= 1
        if (answer.nextAfter === null || answer.entries.length < PAGE) { next = null; break }
      }
      failures.current = 0
      setError(null)
      setMore(next !== null && !running)
      setLink(running ? 'live' : 'ended')
    } catch (caught) {
      failures.current += 1
      setError(caught)
      setLink(running ? 'reconnecting' : 'ended')
    } finally {
      busy.current = false
    }
  }, [repo, id, running])

  useEffect(() => {
    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const loop = async () => {
      await pull(running ? 5 : CHUNK_PAGES)
      if (stopped || !running) return
      const wait = failures.current ? Math.min(1000 * 2 ** failures.current, 10_000) : 1000
      timer = setTimeout(loop, wait)
    }
    void loop()
    return () => { stopped = true; if (timer) clearTimeout(timer) }
  }, [pull, running, attempt])

  return { entries, link, error, more, loadMore: () => void pull(CHUNK_PAGES), reconnect: () => { failures.current = 0; setLink('connecting'); setAttempt((n) => n + 1) } }
}

function useDeviceOutput(repo: string, id: string) {
  const [text, setText] = useState('')
  const [state, setState] = useState<{ offset: number; eof: boolean; size: number | null }>({ offset: 0, eof: false, size: null })
  const [stream, setStream] = useState<'stdout' | 'stderr'>('stdout')
  const read = useMutation({
    mutationFn: (from: number) => api.executionOutput(repo, id, { stream, offset: from, length: 256 * 1024 }),
    onSuccess: (answer) => {
      setText((current) => (answer.offset === 0 ? '' : current) + (answer.text ?? ''))
      setState({ offset: answer.offset + answer.length, eof: answer.eof, size: answer.size })
    },
  })
  return { text, stream, state, read, choose: (next: 'stdout' | 'stderr') => { setStream(next); setText(''); setState({ offset: 0, eof: false, size: null }) } }
}

const keys: { label: string; data?: string; signal?: 'interrupt' | 'eof'; title: string }[] = [
  { label: 'Esc', data: '\x1b', title: 'Escape' },
  { label: 'Tab', data: '\t', title: 'Tab' },
  { label: '↑', data: '\x1b[A', title: 'Up arrow' },
  { label: '↓', data: '\x1b[B', title: 'Down arrow' },
  { label: '←', data: '\x1b[D', title: 'Left arrow' },
  { label: '→', data: '\x1b[C', title: 'Right arrow' },
  { label: 'Ctrl-C', signal: 'interrupt', title: 'Interrupt (Ctrl-C)' },
  { label: 'Ctrl-D', signal: 'eof', title: 'End of input (Ctrl-D)' },
]

/**
 * Output of one execution. A running terminal session is live: keystrokes go to the device and output
 * follows. Anything else is the stored, historical log. The complete output of native sessions can be
 * read from the device itself.
 */
export function TerminalStudio({ repo, execution, canInput }: { repo: string; execution: Execution; canInput: boolean }) {
  const running = execution.status === 'running'
  const live = running && execution.pty
  const interactive = live && canInput
  const log = useLogStream(repo, execution.id, running)
  const device = useDeviceOutput(repo, execution.id)
  const [source, setSource] = useState<'log' | 'device'>('log')
  const [stream, setStream] = useState<Stream>('all')
  const [follow, setFollow] = useState(true)
  const [full, setFull] = useState(false)
  const [line, setLine] = useState('')
  const host = useRef<HTMLDivElement>(null)
  const term = useRef<XTerm | null>(null)
  const written = useRef(0)
  const pending = useRef('')
  const flush = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const followRef = useRef(true)

  const send = useMutation({
    mutationFn: (body: { data?: string; signal?: 'interrupt' | 'eof' }) => api.sendExecutionInput(repo, execution.id, body),
    onError: (error) => toast.error((error as Error).message),
  })
  const sendRef = useRef(send.mutate)
  sendRef.current = send.mutate
  const interactiveRef = useRef(interactive)
  interactiveRef.current = interactive

  const [ready, setReady] = useState(0)
  // Rows follow the visible height; a log without a terminal also follows the width.
  const fit = useCallback(() => {
    const instance = term.current
    const element = host.current
    if (!instance || !element) return
    const cell = (instance as unknown as { _core?: { _renderService?: { dimensions?: { css?: { cell?: { width: number; height: number } } } } } })._core?._renderService?.dimensions?.css?.cell
    const width = cell?.width || 7.6
    const height = cell?.height || 16
    const rows = Math.max(8, Math.floor((element.clientHeight - 8) / height))
    const cols = execution.pty ? PTY_COLUMNS : Math.max(40, Math.floor((element.clientWidth - 16) / width))
    if (rows !== instance.rows || cols !== instance.cols) instance.resize(cols, rows)
  }, [execution.pty])
  // Create the terminal once (client only); keystrokes are batched for 40 ms.
  useEffect(() => {
    let disposed = false
    let instance: XTerm | null = null
    void import('@xterm/xterm').then(({ Terminal }) => {
      if (disposed || !host.current) return
      const styles = getComputedStyle(document.documentElement)
      instance = new Terminal({
        cols: execution.pty ? PTY_COLUMNS : 100, rows: 24, convertEol: true, scrollback: 20_000,
        fontFamily: styles.getPropertyValue('--font-mono') || 'monospace', fontSize: 12.5, lineHeight: 1.25, cursorBlink: false,
        disableStdin: false, screenReaderMode: false,
        theme: { background: '#08080a', foreground: '#e4e4e7', cursor: '#e4e4e7', selectionBackground: '#3f3f46', red: '#f87171', green: '#4ade80', yellow: '#facc15', blue: '#60a5fa' },
      })
      instance.open(host.current)
      instance.onData((data) => {
        if (!interactiveRef.current) return
        if (data === '\x03') return sendRef.current({ signal: 'interrupt' })
        if (data === '\x04') return sendRef.current({ signal: 'eof' })
        pending.current += data
        clearTimeout(flush.current)
        flush.current = setTimeout(() => { const chunk = pending.current; pending.current = ''; if (chunk) sendRef.current({ data: chunk }) }, 40)
      })
      instance.onScroll(() => {
        const buffer = instance!.buffer.active
        const atEnd = buffer.viewportY >= buffer.baseY
        followRef.current = atEnd
        setFollow(atEnd)
      })
      term.current = instance
      written.current = 0
      fit()
      setReady((n) => n + 1)
    })
    return () => { disposed = true; clearTimeout(flush.current); instance?.dispose(); term.current = null }
    // The terminal is rebuilt only for another execution.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [execution.id])
  useEffect(() => {
    const element = host.current
    if (!element) return
    const observer = new ResizeObserver(() => fit())
    observer.observe(element)
    return () => observer.disconnect()
  }, [fit, full])

  // Write what is new; a stream filter or source change rewrites everything.
  const shown = log.entries.filter((entry) => stream === 'all' || entry.stream === stream)
  const colour = !execution.pty
  useEffect(() => { term.current?.reset(); written.current = 0 }, [stream, source])
  useEffect(() => {
    const instance = term.current
    if (!instance) return
    if (source === 'device') {
      instance.reset()
      instance.write(device.text)
      return
    }
    const fresh = shown.slice(written.current)
    if (!fresh.length) return
    instance.write(fresh.map((entry) => colour && entry.stream === 'stderr' ? `\x1b[31m${entry.text}\x1b[0m` : entry.text).join(''))
    written.current = shown.length
    if (followRef.current) instance.scrollToBottom()
  }, [shown, source, device.text, colour, ready])

  useEffect(() => {
    if (!full) return
    const close = (event: KeyboardEvent) => { if (event.key === 'Escape' && !interactive) setFull(false) }
    window.addEventListener('keydown', close)
    document.body.style.overflow = 'hidden'
    return () => { window.removeEventListener('keydown', close); document.body.style.overflow = '' }
  }, [full, interactive])

  const text = source === 'device' ? device.text : shown.map((entry) => entry.text).join('')
  const status = !running ? { tone: 'idle', label: 'Historical log: the command has finished' }
    : !execution.pty ? { tone: 'good', label: 'Running: output follows (no terminal input)' }
    : log.link === 'reconnecting' ? { tone: 'warn', label: 'Reconnecting…' }
    : log.link === 'connecting' ? { tone: 'warn', label: 'Connecting…' }
    : { tone: 'good', label: interactive ? 'Live terminal: type to send keys' : 'Live terminal (read-only: needs push permission)' }

  return (
    <section className={`panel min-w-0 terminal-studio ${full ? 'panel--fullscreen' : ''}`} aria-labelledby="output-title" role={full ? 'dialog' : undefined} aria-modal={full || undefined}>
      <header className="panel-header">
        <h2 id="output-title" className="panel-title"><SquareTerminal size={15} aria-hidden /> {live ? 'Terminal' : 'Output'}</h2>
        <span className="flex flex-wrap items-center gap-2">
          {execution.outputOnDevice !== null && execution.outputOnDevice !== undefined && (
            <span className="segmented" role="group" aria-label="Output source">
              <button type="button" aria-pressed={source === 'log'} onClick={() => setSource('log')}>{live ? 'Live' : 'Stored log'}</button>
              <button type="button" aria-pressed={source === 'device'} onClick={() => setSource('device')}>On device</button>
            </span>
          )}
          {source === 'log' && !execution.pty && (
            <span className="segmented" role="group" aria-label="Stream">
              {(['all', 'stdout', 'stderr'] as const).map((item) => (
                <button key={item} type="button" aria-pressed={stream === item} onClick={() => setStream(item)}>{item === 'all' ? 'All' : item}</button>
              ))}
            </span>
          )}
          {source === 'device' && (
            <span className="segmented" role="group" aria-label="Device stream">
              {(['stdout', 'stderr'] as const).map((item) => (
                <button key={item} type="button" aria-pressed={device.stream === item} onClick={() => device.choose(item)}>{item}</button>
              ))}
            </span>
          )}
          {text && <CopyButton text={text} label="Copy output" />}
          <button type="button" className="button button--sm button--ghost" aria-pressed={full} onClick={() => setFull(!full)}
            aria-label={full ? 'Exit full screen' : 'Show output full screen'} title={full ? 'Exit full screen' : 'Full screen'}>
            {full ? <Minimize2 size={14} aria-hidden /> : <Maximize2 size={14} aria-hidden />}
          </button>
        </span>
      </header>
      <div className="terminal-status" role="status" aria-live="polite">
        <span className={`dot dot--${status.tone}`} aria-hidden />
        <span>{source === 'device' ? 'Complete output kept on the device' : status.label}</span>
        <span className="toolbar-spacer" />
        {log.link === 'reconnecting' && <button type="button" className="button button--sm" onClick={log.reconnect}><RefreshCw size={13} aria-hidden /> Retry now</button>}
        {!follow && source === 'log' && <button type="button" className="button button--sm" onClick={() => { term.current?.scrollToBottom(); followRef.current = true; setFollow(true) }}><ArrowDownToLine size={13} aria-hidden /> Jump to latest</button>}
      </div>
      <div className="terminal-host" ref={host} aria-label={live ? 'Live terminal' : 'Command output'} role="region" />
      {source === 'device' && (
        <div className="terminal-input">
          <HardDriveDownload size={14} className="text-muted" aria-hidden />
          <span className="grow text-[12.5px] text-muted">{device.state.size === null ? 'Not read yet' : `${bytes(device.state.offset)} of ${bytes(device.state.size)} read`}</span>
          {device.read.isError && <span className="text-[12.5px] text-bad">{(device.read.error as Error).message}</span>}
          <button type="button" className="button button--sm" disabled={device.read.isPending || device.state.eof}
            onClick={() => device.read.mutate(device.state.offset)}>{device.state.size === null ? 'Read from device' : device.state.eof ? 'All read' : 'Read more'}</button>
        </div>
      )}
      {source === 'log' && interactive && (
        <div className="terminal-keys">
          <div className="terminal-keyrow" role="group" aria-label="Special keys">
            {keys.map((key) => (
              <button key={key.label} type="button" className="button button--sm" title={key.title} aria-label={key.title} disabled={send.isPending && !!key.signal}
                onClick={() => { send.mutate(key.signal ? { signal: key.signal } : { data: key.data }); term.current?.focus() }}>{key.label}</button>
            ))}
          </div>
          <form className="terminal-input" onSubmit={(event) => { event.preventDefault(); send.mutate({ data: `${line}\n` }); setLine('') }}>
            <span className="mono text-hint" aria-hidden>$</span>
            <input value={line} onChange={(event) => setLine(event.target.value)} placeholder="Type a line (phone keyboards) and press Enter" aria-label="Type a line"
              autoComplete="off" autoCapitalize="off" autoCorrect="off" spellCheck={false} enterKeyHint="send" />
            <button type="submit" className="button button--sm" disabled={send.isPending}><CornerDownLeft size={13} aria-hidden /> Send</button>
          </form>
        </div>
      )}
      <footer className="panel-footer flex flex-wrap items-center gap-x-4 gap-y-1">
        <span>{log.entries.length} log entries · {bytes(execution.logBytes)}</span>
        {execution.logTruncated && <span className="text-warn">The stored log was truncated</span>}
        {execution.pty && <span>Terminal {PTY_COLUMNS} columns wide</span>}
        {log.more && <button type="button" className="button button--sm" onClick={log.loadMore}>Load the next {CHUNK_PAGES * PAGE} entries</button>}
      </footer>
      {log.error !== null && log.link !== 'reconnecting' && <div className="panel-body"><ErrorBox error={log.error} /></div>}
    </section>
  )
}
