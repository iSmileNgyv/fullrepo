'use client'

import { useState } from 'react'
import type { FormEvent } from 'react'
import Link from 'next/link'
import { useParams } from 'next/navigation'
import { useMutation, useQuery } from '@tanstack/react-query'
import { ArrowLeft, ArrowRight, Camera, Globe2, Monitor, RotateCw, Smartphone, Tablet, X } from 'lucide-react'
import { api, ApiError } from '../../lib/api'
import type { BrowserConsoleEntry, BrowserNetworkEntry, BrowserOp, BrowserState } from '../../lib/api'
import { useRepoCtx } from '../../components/RepoLayout'
import { ErrorBox, PageHeader, Skeleton } from '../../components/ui'
import { workspaceTitle, workspaceUrl } from '../../components/runtimeParts'

const viewports = [
  { key: 'desktop', label: 'Desktop', icon: Monitor },
  { key: 'tablet', label: 'Tablet', icon: Tablet },
  { key: 'mobile', label: 'Mobile', icon: Smartphone },
] as const
type Panel = 'console' | 'network' | 'inspect'

/**
 * The browser of a native session, driven from the web through the same operations an AI client uses.
 * The device does the work and keeps full artifacts; the server returns bounded answers and records
 * navigation, interaction and closing in the audit log.
 */
export default function BrowserStudio() {
  const { key: repo, perms } = useRepoCtx()
  const { id } = useParams<{ id: string }>()
  const workspace = useQuery({ queryKey: ['workspace', repo, id], queryFn: () => api.workspace(repo, id) })
  const [address, setAddress] = useState('http://localhost:3000/')
  const [viewport, setViewport] = useState<(typeof viewports)[number]['key']>('desktop')
  const [fullPage, setFullPage] = useState(false)
  const [page, setPage] = useState<BrowserState | null>(null)
  const [panel, setPanel] = useState<Panel>('console')
  const [consoleEntries, setConsole] = useState<BrowserConsoleEntry[]>([])
  const [network, setNetwork] = useState<BrowserNetworkEntry[]>([])
  const [aria, setAria] = useState<string>('')

  const run = useMutation({
    mutationFn: ({ op, body }: { op: BrowserOp; body?: Record<string, unknown> }) => api.browser(repo, id, op, body),
    onSuccess: (answer, { op }) => {
      if (op === 'console') setConsole((answer.entries as BrowserConsoleEntry[]) ?? [])
      else if (op === 'network') setNetwork((answer.entries as BrowserNetworkEntry[]) ?? [])
      else if (op === 'inspect') setAria(answer.text ?? '')
      else if (op === 'close') { setPage(null); setConsole([]); setNetwork([]); setAria('') }
      else setPage((previous) => ({ ...previous, ...answer, screenshot: answer.screenshot ?? previous?.screenshot }))
      if (answer.url && op !== 'close') setAddress(answer.url)
    },
  })
  const go = (body: Record<string, unknown>) => run.mutate({ op: 'navigate', body: { ...body, viewport, screenshot: true, fullPage } })
  const submit = (event: FormEvent) => { event.preventDefault(); go({ url: address }) }
  const refreshPanel = (next: Panel) => {
    setPanel(next)
    run.mutate(next === 'inspect' ? { op: 'inspect', body: { mode: 'aria' } } : { op: next, body: { limit: 100 } })
  }

  if (workspace.isPending) return <Skeleton label="Loading workspace" />
  if (workspace.isError) return <ErrorBox error={workspace.error} />
  const w = workspace.data
  const native = w.backend === 'native'
  const usable = native && w.status === 'ready' && w.runner.status === 'online' && perms?.permissions.canPush === true
  const shot = page?.screenshot?.image
  const error = run.error instanceof ApiError ? run.error : null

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
        <div className="studio">
          <div className="studio-main panel">
            <form className="studio-bar" onSubmit={submit}>
              <button type="button" className="button button--sm button--ghost" aria-label="Back" disabled={!page || run.isPending} onClick={() => go({ back: true })}><ArrowLeft size={14} aria-hidden /></button>
              <button type="button" className="button button--sm button--ghost" aria-label="Forward" disabled={!page || run.isPending} onClick={() => go({ forward: true })}><ArrowRight size={14} aria-hidden /></button>
              <button type="button" className="button button--sm button--ghost" aria-label="Reload" disabled={!page || run.isPending} onClick={() => go({ reload: true })}><RotateCw size={14} aria-hidden /></button>
              <label className="studio-address">
                <Globe2 size={14} className="text-muted" aria-hidden />
                <input value={address} onChange={(event) => setAddress(event.target.value)} aria-label="Address" spellCheck={false} />
              </label>
              <button type="submit" className="button button--sm button--primary" disabled={run.isPending}>Open</button>
              <span className="segmented" role="group" aria-label="Viewport">
                {viewports.map(({ key, label, icon: Icon }) => (
                  <button key={key} type="button" aria-pressed={viewport === key} aria-label={label} title={label}
                    onClick={() => { setViewport(key); if (page) go({ viewport: key }) }}><Icon size={14} aria-hidden /></button>
                ))}
              </span>
              <label className="flex items-center gap-1.5 text-[12.5px] text-muted"><input type="checkbox" checked={fullPage} onChange={(event) => setFullPage(event.target.checked)} /> Full page</label>
              <button type="button" className="button button--sm" disabled={!page || run.isPending} onClick={() => run.mutate({ op: 'screenshot', body: { fullPage } })}><Camera size={14} aria-hidden /> Screenshot</button>
            </form>
            {error && <div className="panel-body"><ErrorBox error={error} /></div>}
            <div className="studio-canvas" aria-busy={run.isPending}>
              {shot ? (
                // The device returns a bounded PNG or JPEG; full-resolution files stay on the device.
                // eslint-disable-next-line @next/next/no-img-element
                <img src={`data:${shot.mimeType};base64,${shot.data}`} alt={`Screenshot of ${page?.title || page?.url || 'the page'}`} />
              ) : (
                <p className="empty-note">{run.isPending ? 'Waiting for the device…' : 'Open a page to see it here.'}</p>
              )}
            </div>
            {page && (
              <footer className="panel-footer flex flex-wrap gap-x-4 gap-y-1">
                <span className="truncate" title={page.title ?? ''}>{page.title || 'Untitled'}</span>
                {page.status !== undefined && page.status !== null && <span className={page.status >= 400 ? 'text-bad' : undefined}>HTTP {page.status}</span>}
                {page.viewport && <span>{page.viewport.width}×{page.viewport.height}</span>}
                {page.screenshot?.imageBytes && <span>{Math.round(page.screenshot.imageBytes / 1024)} KB {page.screenshot.format}</span>}
              </footer>
            )}
          </div>
          <aside className="panel studio-side" aria-label="Diagnostics">
            <div className="tabs" role="tablist" aria-label="Diagnostics">
              {(['console', 'network', 'inspect'] as const).map((item) => (
                <button key={item} type="button" role="tab" aria-selected={panel === item} disabled={!page} onClick={() => refreshPanel(item)}>
                  {item === 'console' ? 'Console' : item === 'network' ? 'Network' : 'Accessibility'}
                </button>
              ))}
            </div>
            <div className="studio-panel" role="tabpanel">
              {!page ? <p className="empty-note">Diagnostics appear after a page opens.</p>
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
                : <pre className="prompt-box" style={{ maxHeight: 'none' }}>{aria || 'No accessibility tree.'}</pre>}
            </div>
          </aside>
        </div>
      )}
    </>
  )
}
