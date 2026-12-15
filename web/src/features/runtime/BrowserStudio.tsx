'use client'

import { useEffect, useRef, useState } from 'react'
import type { FormEvent, PointerEvent as ReactPointerEvent } from 'react'
import Link from 'next/link'
import { useParams } from 'next/navigation'
import { useMutation, useQuery } from '@tanstack/react-query'
import { ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Camera, Expand, Globe2, Maximize2, Minimize2, Minus, Monitor, MousePointerClick, Plus, RotateCw, Smartphone, Tablet, X } from 'lucide-react'
import { api, ApiError } from '../../lib/api'
import type { BrowserConsoleEntry, BrowserNetworkEntry, BrowserOp, BrowserState } from '../../lib/api'
import { useRepoCtx } from '../../components/RepoLayout'
import { SplitView } from '../../components/SplitView'
import { ErrorBox, PageHeader, Skeleton } from '../../components/ui'
import { workspaceTitle, workspaceUrl } from '../../components/runtimeParts'

const viewports = [
  { key: 'desktop', label: 'Desktop', icon: Monitor },
  { key: 'tablet', label: 'Tablet', icon: Tablet },
  { key: 'mobile', label: 'Mobile', icon: Smartphone },
] as const
type Panel = 'interact' | 'console' | 'network' | 'inspect'

/** What the device can do to an element (docs/NATIVE-AGENT.md#browser): elements are found by role and name,
 *  label, text, placeholder, test id or CSS selector, never by screen coordinates. */
const actions = [
  { key: 'click', label: 'Click', value: false },
  { key: 'fill', label: 'Fill', value: true },
  { key: 'type', label: 'Type keys', value: true },
  { key: 'select', label: 'Select option', value: true },
  { key: 'check', label: 'Check', value: false },
  { key: 'uncheck', label: 'Uncheck', value: false },
  { key: 'hover', label: 'Hover', value: false },
  { key: 'focus', label: 'Focus', value: false },
  { key: 'clear', label: 'Clear', value: false },
  { key: 'press', label: 'Press key', value: false },
] as const
type Action = (typeof actions)[number]['key']
const targets = [
  { key: 'role', label: 'Role and name' },
  { key: 'label', label: 'Label' },
  { key: 'text', label: 'Text' },
  { key: 'placeholder', label: 'Placeholder' },
  { key: 'testId', label: 'Test id' },
  { key: 'selector', label: 'CSS selector' },
] as const
type TargetKind = (typeof targets)[number]['key']
const keysToPress = ['Enter', 'Tab', 'Escape', 'ArrowDown', 'ArrowUp', 'PageDown', 'PageUp', 'Backspace']

/** Explains the device's refusals in the page's words. */
function describe(error: unknown) {
  if (!(error instanceof ApiError)) return null
  const hints: Record<string, string> = {
    origin_not_allowed: 'This address is not allowed. The device opens loopback addresses and the origins its owner listed with fr agent share --browser-origin.',
    browser_unavailable: 'The browser is not available on the device. Its owner can install it with fr agent browser install.',
    runner_offline: 'The device went offline. Reconnect when it is back.',
    handoff_active: 'A person has the browser on the device (browser handoff). It comes back when they press Resume AI or Cancel there.',
    workspace_not_ready: 'The session is not ready any more.',
  }
  return hints[error.code] ?? null
}

/** A screenshot that fits the frame, or is shown at a zoom level and panned by dragging. */
function Viewer({ image, alt, busy, onFull, full }: { image?: { mimeType: string; data: string }; alt: string; busy: boolean; onFull: () => void; full: boolean }) {
  const [zoom, setZoom] = useState<number | 'fit'>('fit')
  const frame = useRef<HTMLDivElement>(null)
  const drag = useRef<{ x: number; y: number; left: number; top: number } | null>(null)
  const step = (delta: number) => setZoom((current) => Math.min(4, Math.max(0.25, Math.round(((current === 'fit' ? 1 : current) + delta) * 100) / 100)))
  const start = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (zoom === 'fit' || !frame.current) return
    drag.current = { x: event.clientX, y: event.clientY, left: frame.current.scrollLeft, top: frame.current.scrollTop }
    frame.current.setPointerCapture(event.pointerId)
  }
  const move = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (!drag.current || !frame.current) return
    frame.current.scrollLeft = drag.current.left - (event.clientX - drag.current.x)
    frame.current.scrollTop = drag.current.top - (event.clientY - drag.current.y)
  }
  return (
    <div className="studio-viewer">
      <div className="studio-zoom" role="group" aria-label="Screenshot zoom">
        <button type="button" className="button button--sm button--ghost" aria-pressed={zoom === 'fit'} onClick={() => setZoom('fit')} title="Fit to frame"><Expand size={13} aria-hidden /> Fit</button>
        <button type="button" className="button button--sm button--ghost" onClick={() => step(-0.25)} aria-label="Zoom out"><Minus size={13} aria-hidden /></button>
        <span className="mono text-[12px]" aria-live="polite">{zoom === 'fit' ? 'fit' : `${Math.round(zoom * 100)}%`}</span>
        <button type="button" className="button button--sm button--ghost" onClick={() => step(0.25)} aria-label="Zoom in"><Plus size={13} aria-hidden /></button>
        <button type="button" className="button button--sm button--ghost" aria-pressed={zoom === 1} onClick={() => setZoom(1)}>100%</button>
        <span className="toolbar-spacer" />
        <button type="button" className="button button--sm button--ghost" onClick={onFull} aria-label={full ? 'Exit full screen' : 'Show the page full screen'}>{full ? <Minimize2 size={14} aria-hidden /> : <Maximize2 size={14} aria-hidden />}</button>
      </div>
      <div ref={frame} className={`studio-canvas ${zoom === 'fit' ? '' : 'studio-canvas--zoomed'}`} aria-busy={busy}
        tabIndex={zoom === 'fit' ? undefined : 0} aria-label={zoom === 'fit' ? undefined : 'Screenshot; drag or use arrow keys to pan'}
        onPointerDown={start} onPointerMove={move} onPointerUp={() => { drag.current = null }} onPointerCancel={() => { drag.current = null }}>
        {image ? (
          // A bounded PNG or JPEG from the device; full-resolution files stay on the device.
          // eslint-disable-next-line @next/next/no-img-element
          <img src={`data:${image.mimeType};base64,${image.data}`} alt={alt} draggable={false}
            style={zoom === 'fit' ? undefined : { width: `calc(${zoom} * var(--shot-width, 960px))`, maxWidth: 'none' }}
            onLoad={(event) => event.currentTarget.parentElement?.style.setProperty('--shot-width', `${event.currentTarget.naturalWidth}px`)} />
        ) : <p className="empty-note">{busy ? 'Waiting for the device…' : 'Open a page to see it here.'}</p>}
      </div>
    </div>
  )
}

export default function BrowserStudio() {
  const { key: repo, perms } = useRepoCtx()
  const { id } = useParams<{ id: string }>()
  const workspace = useQuery({ queryKey: ['workspace', repo, id], queryFn: () => api.workspace(repo, id) })
  const [address, setAddress] = useState('http://localhost:3000/')
  const [viewport, setViewport] = useState<(typeof viewports)[number]['key']>('desktop')
  const [fullPage, setFullPage] = useState(false)
  const [full, setFull] = useState(false)
  const [page, setPage] = useState<BrowserState | null>(null)
  const [panel, setPanel] = useState<Panel>('interact')
  const [consoleEntries, setConsole] = useState<BrowserConsoleEntry[]>([])
  const [network, setNetwork] = useState<BrowserNetworkEntry[]>([])
  const [aria, setAria] = useState('')
  const [action, setAction] = useState<Action>('click')
  const [targetKind, setTargetKind] = useState<TargetKind>('role')
  const [role, setRole] = useState('button')
  const [targetValue, setTargetValue] = useState('')
  const [value, setValue] = useState('')
  const [key, setKey] = useState('Enter')
  const [lost, setLost] = useState(false)

  useEffect(() => {
    if (!full) return
    const close = (event: KeyboardEvent) => { if (event.key === 'Escape') setFull(false) }
    window.addEventListener('keydown', close)
    document.body.style.overflow = 'hidden'
    return () => { window.removeEventListener('keydown', close); document.body.style.overflow = '' }
  }, [full])

  const run = useMutation({
    mutationFn: ({ op, body }: { op: BrowserOp; body?: Record<string, unknown> }) => api.browser(repo, id, op, body),
    onSuccess: (answer, { op }) => {
      setLost(false)
      if (op === 'console') setConsole((answer.entries as BrowserConsoleEntry[]) ?? [])
      else if (op === 'network') setNetwork((answer.entries as BrowserNetworkEntry[]) ?? [])
      else if (op === 'inspect') setAria(answer.text ?? '')
      else if (op === 'close') { setPage(null); setConsole([]); setNetwork([]); setAria('') }
      else setPage((previous) => ({ ...previous, ...answer, screenshot: answer.screenshot ?? previous?.screenshot }))
      if (answer.url && op !== 'close') setAddress(answer.url)
    },
    onError: (error) => { if (error instanceof ApiError && ['runner_offline', 'workspace_not_ready'].includes(error.code)) setLost(true) },
  })
  const go = (body: Record<string, unknown>) => run.mutate({ op: 'navigate', body: { ...body, viewport, screenshot: true, fullPage } })
  const submit = (event: FormEvent) => { event.preventDefault(); go({ url: address }) }
  const show = (next: Panel) => {
    setPanel(next)
    if (!page || next === 'interact') return
    run.mutate(next === 'inspect' ? { op: 'inspect', body: { mode: 'aria' } } : { op: next, body: { limit: 100 } })
  }
  const needsValue = actions.find((item) => item.key === action)?.value === true
  const target = (): Record<string, unknown> => {
    if (!targetValue.trim()) return {}
    if (targetKind === 'role') return { role, name: targetValue.trim() }
    return { [targetKind]: targetValue.trim() }
  }
  const interact = (event: FormEvent) => {
    event.preventDefault()
    const body: Record<string, unknown> = { action, ...target(), screenshot: true }
    if (action === 'press') body.key = key
    if (needsValue) body[action === 'select' ? 'values' : 'value'] = action === 'select' ? [value] : value
    run.mutate({ op: 'interact', body })
  }
  /** An accessibility line such as `- button "Save"` becomes the target. */
  const pick = (lineRole: string, name: string) => { setPanel('interact'); setTargetKind('role'); setRole(lineRole); setTargetValue(name) }

  if (workspace.isPending) return <Skeleton label="Loading workspace" />
  if (workspace.isError) return <ErrorBox error={workspace.error} />
  const w = workspace.data
  const native = w.backend === 'native'
  const usable = native && w.status === 'ready' && w.runner.status === 'online' && perms?.permissions.canPush === true
  const error = run.error instanceof ApiError ? run.error : null
  const hint = describe(run.error)

  const diagnostics = (
    <aside className="studio-side" aria-label="Browser tools">
      <div className="tabs" role="tablist" aria-label="Browser tools">
        {(['interact', 'console', 'network', 'inspect'] as const).map((item) => (
          <button key={item} type="button" role="tab" aria-selected={panel === item} onClick={() => show(item)}>
            {item === 'interact' ? 'Interact' : item === 'console' ? 'Console' : item === 'network' ? 'Network' : 'Accessibility'}
          </button>
        ))}
      </div>
      <div className="studio-panel" role="tabpanel">
        {panel === 'interact' ? (
          <form className="panel-body stack" style={{ gap: 10 }} onSubmit={interact}>
            <label className="studio-field"><span>Action</span>
              <select className="select" value={action} onChange={(event) => setAction(event.target.value as Action)}>
                {actions.map((item) => <option key={item.key} value={item.key}>{item.label}</option>)}
              </select></label>
            <label className="studio-field"><span>Find the element by</span>
              <select className="select" value={targetKind} onChange={(event) => setTargetKind(event.target.value as TargetKind)}>
                {targets.map((item) => <option key={item.key} value={item.key}>{item.label}</option>)}
              </select></label>
            <div className="flex gap-2">
              {targetKind === 'role' && <input className="select" style={{ width: 110 }} value={role} onChange={(event) => setRole(event.target.value)} aria-label="Role" spellCheck={false} />}
              <input className="select grow" value={targetValue} onChange={(event) => setTargetValue(event.target.value)} aria-label={targetKind === 'role' ? 'Accessible name' : targets.find((item) => item.key === targetKind)!.label}
                placeholder={action === 'press' ? 'Optional: leave empty for the page' : targetKind === 'role' ? 'Save' : ''} spellCheck={false} />
            </div>
            {needsValue && <label className="studio-field"><span>{action === 'select' ? 'Option' : 'Text'}</span><input className="select" value={value} onChange={(event) => setValue(event.target.value)} /></label>}
            {action === 'press' && <label className="studio-field"><span>Key</span>
              <select className="select" value={key} onChange={(event) => setKey(event.target.value)}>{keysToPress.map((item) => <option key={item}>{item}</option>)}</select></label>}
            <button type="submit" className="button button--primary" disabled={!page || run.isPending || (action !== 'press' && !targetValue.trim())}><MousePointerClick size={14} aria-hidden /> Run</button>
            <div className="flex flex-wrap items-center gap-2">
              <span className="section-note">Scroll the page</span>
              <button type="button" className="button button--sm" disabled={!page || run.isPending} aria-label="Scroll up" onClick={() => run.mutate({ op: 'interact', body: { action: 'scroll', y: -600, screenshot: true } })}><ArrowUp size={13} aria-hidden /></button>
              <button type="button" className="button button--sm" disabled={!page || run.isPending} aria-label="Scroll down" onClick={() => run.mutate({ op: 'interact', body: { action: 'scroll', y: 600, screenshot: true } })}><ArrowDown size={13} aria-hidden /></button>
            </div>
            <p className="checkpoint-provenance">Elements are found by role and name, label, text, placeholder, test id or selector; clicking on the picture itself is not supported by the device. Pick an element from Accessibility to fill this in. Typed text is not stored, only its length is audited.</p>
          </form>
        ) : !page ? <p className="empty-note">Diagnostics appear after a page opens.</p>
          : panel === 'console' ? (consoleEntries.length === 0 ? <p className="empty-note">No console messages. Select Console again to refresh.</p> : (
            <ul className="row-list">{consoleEntries.map((entry) => (
              <li key={entry.seq} className={`studio-log studio-log--${entry.level}`}><span className="mono">{entry.level}</span><span>{entry.text}{entry.source && <small className="block text-muted">{entry.source}</small>}</span></li>
            ))}</ul>
          ))
          : panel === 'network' ? (network.length === 0 ? <p className="empty-note">No requests recorded.</p> : (
            <table className="dt studio-network">
              <thead><tr><th scope="col">Status</th><th scope="col">Request</th><th scope="col" className="num">ms</th></tr></thead>
              <tbody>{network.map((entry) => (
                <tr key={entry.seq}>
                  <td className={`mono ${entry.failure || (entry.status ?? 0) >= 400 ? 'text-bad' : ''}`}>{entry.failure ? 'failed' : entry.pending ? '…' : entry.status}</td>
                  <td className="fill"><span className="block truncate" title={entry.url}><span className="text-muted">{entry.method}</span> {entry.url}</span><small className="text-muted">{entry.type}{entry.mimeType && ` · ${entry.mimeType}`}</small></td>
                  <td className="num text-muted">{entry.ms ?? '—'}</td>
                </tr>
              ))}</tbody>
            </table>
          ))
          : (
            <ul className="studio-aria" aria-label="Accessibility tree">
              {(aria || 'No accessibility tree.').split('\n').map((text, index) => {
                const match = /^(\s*)- ([a-z]+) "(.+?)"/.exec(text)
                return (
                  <li key={index} style={{ paddingInlineStart: (match?.[1].length ?? 0) * 6 }}>
                    {match ? <button type="button" onClick={() => pick(match[2], match[3])} title="Use as the target">{text.trim()}</button> : <span>{text.trim()}</span>}
                  </li>
                )
              })}
            </ul>
          )}
      </div>
    </aside>
  )

  return (
    <>
      <PageHeader
        eyebrow={<><Link className="link-quiet" href={workspaceUrl(repo, id)}>{workspaceTitle(w)}</Link><span className="text-hint">/</span><span>Browser</span></>}
        title="Browser Studio"
        subtitle={`Chromium on ${w.runner.name}: loopback addresses and the origins the device owner allowed`}
        actions={page && <button type="button" className="button" disabled={run.isPending} onClick={() => run.mutate({ op: 'close' })}><X size={14} aria-hidden /> Close browser</button>}
      />
      {!usable ? (
        <div className="panel"><p className="empty-note">
          <strong>The browser is not available here</strong>
          {!native ? 'Only native sessions on a connected device have a browser; sandbox workspaces do not.'
            : w.status !== 'ready' ? `The workspace is ${w.status}.`
            : w.runner.status !== 'online' ? `${w.runner.name} is offline.`
            : 'Driving the browser needs push permission on this repository.'}
        </p></div>
      ) : (
        <div className={`studio panel ${full ? 'panel--fullscreen' : ''}`} role={full ? 'dialog' : undefined} aria-modal={full || undefined} aria-label={full ? 'Browser Studio' : undefined}>
          <form className="studio-bar" onSubmit={submit}>
            <button type="button" className="button button--sm button--ghost" aria-label="Back" disabled={!page || run.isPending} onClick={() => go({ back: true })}><ArrowLeft size={14} aria-hidden /></button>
            <button type="button" className="button button--sm button--ghost" aria-label="Forward" disabled={!page || run.isPending} onClick={() => go({ forward: true })}><ArrowRight size={14} aria-hidden /></button>
            <button type="button" className="button button--sm button--ghost" aria-label="Reload" disabled={!page || run.isPending} onClick={() => go({ reload: true })}><RotateCw size={14} aria-hidden /></button>
            <label className="studio-address">
              <Globe2 size={14} className="text-muted" aria-hidden />
              <input value={address} onChange={(event) => setAddress(event.target.value)} aria-label="Address" spellCheck={false} inputMode="url" autoCapitalize="off" />
            </label>
            <button type="submit" className="button button--sm button--primary" disabled={run.isPending}>Open</button>
            <span className="segmented" role="group" aria-label="Viewport">
              {viewports.map(({ key: size, label, icon: Icon }) => (
                <button key={size} type="button" aria-pressed={viewport === size} aria-label={label} title={label}
                  onClick={() => { setViewport(size); if (page) go({ viewport: size }) }}><Icon size={14} aria-hidden /></button>
              ))}
            </span>
            <label className="studio-check"><input type="checkbox" checked={fullPage} onChange={(event) => setFullPage(event.target.checked)} /> Full page</label>
            <button type="button" className="button button--sm" disabled={!page || run.isPending} onClick={() => run.mutate({ op: 'screenshot', body: { fullPage } })}><Camera size={14} aria-hidden /> Screenshot</button>
          </form>
          {error && (
            <div className="studio-error" role="alert">
              <span>{hint ?? error.message}</span>
              {lost && <button type="button" className="button button--sm" onClick={() => go({ url: address })}>Reconnect</button>}
            </div>
          )}
          <SplitView label="Resize browser tools" side="end" size="34%" className="studio-split" aside={diagnostics}>
            <div className="studio-main">
              <Viewer image={page?.screenshot?.image} alt={`Screenshot of ${page?.title || page?.url || 'the page'}`} busy={run.isPending} full={full} onFull={() => setFull(!full)} />
              {page && (
                <footer className="panel-footer flex flex-wrap gap-x-4 gap-y-1">
                  <span className="truncate" title={page.title ?? ''}>{page.title || 'Untitled'}</span>
                  {page.status !== undefined && page.status !== null && <span className={page.status >= 400 ? 'text-bad' : undefined}>HTTP {page.status}</span>}
                  {page.viewport && <span>{page.viewport.width}×{page.viewport.height}</span>}
                  {page.screenshot?.imageBytes && <span>{Math.round(page.screenshot.imageBytes / 1024)} KB {page.screenshot.format}</span>}
                </footer>
              )}
            </div>
          </SplitView>
        </div>
      )}
    </>
  )
}
