'use client'

import { useState } from 'react'
import Link from 'next/link'
import { useQuery } from '@tanstack/react-query'
import { AlertTriangle, CheckCircle2, CircleDashed, GitBranch, History, ShieldCheck } from 'lucide-react'
import { api, ApiError } from '../lib/api'
import type { CheckpointDetail, FreshnessVerdict } from '../lib/api'
import { fullDate, shortId, timeAgo } from '../lib/format'
import { commitUrl, treeUrl } from '../lib/refs'
import { ErrorBox, Skeleton } from './ui'

const verdicts: Record<FreshnessVerdict, { label: string; tone: string; hint: string }> = {
  current: { label: 'Current', tone: 'chip--good', hint: 'Nothing changed since this checkpoint was saved.' },
  changed: { label: 'Changed since checkpoint', tone: 'chip--warn', hint: 'Check the warnings before continuing from it.' },
  unknown: { label: 'Not verifiable', tone: '', hint: 'The server could not compare the current state.' },
}

export function FreshnessChip({ verdict }: { verdict: FreshnessVerdict }) {
  const v = verdicts[verdict] ?? verdicts.unknown
  return <span className={`chip ${v.tone}`} title={v.hint}>{v.label}</span>
}

export function authorLabel(author: CheckpointDetail['author']) {
  return author.agent ?? (author.actorKind === 'ai' ? 'AI client' : 'Person')
}

function List({ title, items, icon: Icon, tone }: { title: string; items: string[]; icon: typeof CheckCircle2; tone: string }) {
  if (items.length === 0) return null
  return (
    <div>
      <h3 className="checkpoint-heading">{title} <span className="text-hint">{items.length}</span></h3>
      <ul className="checkpoint-list">
        {items.map((item, index) => <li key={index}><Icon size={14} className={tone} aria-hidden /><span>{item}</span></li>)}
      </ul>
    </div>
  )
}

/** The handoff a new client would read: what the AI wrote, and what the server verified and checked now. */
export function CheckpointPanel({ repo, taskRef, latestVersion }: { repo: string; taskRef: string; latestVersion: number }) {
  const [version, setVersion] = useState(latestVersion)
  const versions = useQuery({
    queryKey: ['checkpoints', repo, 'versions', taskRef],
    queryFn: () => api.checkpoints(repo, { taskRef, limit: 20 }),
    enabled: latestVersion > 1,
  })
  const detail = useQuery({
    queryKey: ['checkpoints', repo, 'detail', taskRef, version],
    queryFn: () => api.checkpoint(repo, taskRef, version),
    retry: false,
  })
  const c = detail.data
  const verified = c?.verified as { branch?: { name: string; head: string | null } | null; workspace?: { id?: string; backend?: string; device?: { name?: string | null }; changes?: { count?: number } } | null } | undefined

  return (
    <section className="panel" aria-labelledby="checkpoint-title">
      <header className="panel-header">
        <h2 id="checkpoint-title" className="panel-title"><History size={15} aria-hidden /> AI checkpoint</h2>
        <div className="flex items-center gap-2">
          {c?.freshness && <FreshnessChip verdict={c.freshness.verdict} />}
          {latestVersion > 1 ? (
            <select className="select" style={{ minHeight: 28, fontSize: 12 }} aria-label="Checkpoint version" value={version}
              onChange={(event) => setVersion(Number(event.target.value))}>
              {(versions.data?.checkpoints ?? [{ version: latestVersion }]).map((item) => (
                <option key={item.version} value={item.version}>Version {item.version}{item.version === latestVersion ? ' (latest)' : ''}</option>
              ))}
            </select>
          ) : <span className="chip chip--mono">v{latestVersion}</span>}
        </div>
      </header>
      {detail.isPending ? <div className="panel-body"><Skeleton label="Loading checkpoint" /></div> : detail.isError ? (
        detail.error instanceof ApiError && detail.error.code === 'checkpoint_not_found'
          ? <p className="empty-note">This checkpoint has expired or is not visible to you.</p>
          : <div className="panel-body"><ErrorBox error={detail.error} /></div>
      ) : c && (
        <div className="checkpoint">
          <div className="checkpoint-main">
            <div>
              <h3 className="checkpoint-heading">Objective</h3>
              <p className="checkpoint-objective">{c.summary.objective}</p>
            </div>
            {c.summary.nextAction && (
              <div className="checkpoint-next">
                <span className="checkpoint-heading">Next action</span>
                <p>{c.summary.nextAction}</p>
              </div>
            )}
            {(c.freshness?.warnings?.length ?? 0) > 0 && (
              <ul className="checkpoint-warnings" aria-label="Freshness warnings">
                {c.freshness!.warnings!.map((warning, index) => <li key={index}><AlertTriangle size={14} aria-hidden />{warning}</li>)}
              </ul>
            )}
            <div className="checkpoint-columns">
              <List title="Remaining" items={c.summary.remaining} icon={CircleDashed} tone="text-warn" />
              <List title="Completed" items={c.summary.completed} icon={CheckCircle2} tone="text-good" />
            </div>
            <List title="Acceptance criteria" items={c.summary.acceptanceCriteria} icon={ShieldCheck} tone="text-muted" />
            <List title="Known failures and blockers" items={c.summary.blockers} icon={AlertTriangle} tone="text-bad" />
            {c.summary.decisions.length > 0 && (
              <div>
                <h3 className="checkpoint-heading">Decisions <span className="text-hint">{c.summary.decisions.length}</span></h3>
                <dl className="checkpoint-decisions">
                  {c.summary.decisions.map((item, index) => (
                    <div key={index}><dt>{item.decision}</dt><dd>{item.reason}</dd></div>
                  ))}
                </dl>
              </div>
            )}
          </div>
          <aside className="checkpoint-facts" aria-label="Checkpoint facts">
            <dl className="kv">
              <dt>Saved</dt><dd><time dateTime={c.createdAt} title={fullDate(c.createdAt)}>{timeAgo(c.createdAt)}</time></dd>
              <dt>By</dt><dd>{authorLabel(c.author)}</dd>
              {verified?.branch && <><dt>Branch</dt><dd><Link className="mono" href={treeUrl(repo, verified.branch.name)}><GitBranch size={12} className="inline" aria-hidden /> {verified.branch.name}</Link></dd></>}
              {verified?.branch?.head && <><dt>Head</dt><dd><Link className="mono" href={commitUrl(repo, verified.branch.head)}>{shortId(verified.branch.head)}</Link></dd></>}
              {verified?.workspace?.id && <><dt>Workspace</dt><dd><span className="mono">{verified.workspace.id}</span>{verified.workspace.backend && <span className="text-muted"> · {verified.workspace.backend}</span>}</dd></>}
              {verified?.workspace?.device?.name && <><dt>Device</dt><dd>{verified.workspace.device.name}</dd></>}
              {typeof verified?.workspace?.changes?.count === 'number' && <><dt>Changed files</dt><dd>{verified.workspace.changes.count}</dd></>}
              {c.freshness?.branch && <><dt>Branch now</dt><dd>{c.freshness.branch.status}{c.freshness.branch.commitsSince ? `, ${c.freshness.branch.commitsSince} commits since` : ''}</dd></>}
              {c.freshness?.workspace && <><dt>Workspace now</dt><dd>{c.freshness.workspace.changes}{c.freshness.workspace.reason ? ` · ${c.freshness.workspace.reason}` : ''}</dd></>}
              <dt>Expires</dt><dd><time dateTime={c.expiresAt}>{fullDate(c.expiresAt)}</time></dd>
            </dl>
            {c.summary.evidence.length > 0 && (
              <div>
                <h3 className="checkpoint-heading">Evidence</h3>
                <ul className="checkpoint-evidence">
                  {c.summary.evidence.map((item, index) => <li key={index}><span>{item.label}</span><code className="mono">{item.ref}</code></li>)}
                </ul>
              </div>
            )}
            <p className="checkpoint-provenance">
              The summary was written by the AI client and checked only for size and secrets. Branch, head, workspace and
              freshness come from the server.
            </p>
          </aside>
        </div>
      )}
    </section>
  )
}
