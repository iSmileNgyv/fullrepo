'use client'

import { useEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import Link from 'next/link'
import { useQuery } from '@tanstack/react-query'
import { AlertTriangle, CheckCircle2, CircleDashed, GitBranch, GitCompare, History, Info, MessageSquareText, ShieldCheck, SquareTerminal } from 'lucide-react'
import { api, ApiError } from '../lib/api'
import type { CheckpointDetail, CheckpointSummary, FreshnessVerdict } from '../lib/api'
import { fullDate, shortId, timeAgo } from '../lib/format'
import { commitUrl, treeUrl } from '../lib/refs'
import { CopyButton, ErrorBox, Skeleton } from './ui'
import { Collapsible, executionUrl, workspaceUrl } from './runtimeParts'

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

interface Verified {
  branch?: { name: string; head: string | null } | null
  workspace?: { id?: string; backend?: string; device?: { name?: string | null }; changes?: { count?: number } } | null
  executions?: { id: string; status?: string; command?: string }[]
}

interface FreshExecution { id: string; status: string; command?: string; checkpointStatus?: string | null; startedAfterCheckpoint?: boolean; advice?: string }

interface Freshness {
  verdict: FreshnessVerdict
  checkedAt: string
  latestVersion: number
  superseded: boolean
  branch?: { name: string; status: string; commitsSince?: number; commits?: { id: string; message: string; authorUid: string | null; createdAt: string }[] } | null
  defaultBranch?: { name: string; moved?: boolean } | null
  workspace?: { id?: string; changes: string; reason?: string | null; status?: string; baseCommitChanged?: boolean; differences?: { path: string; atCheckpoint: { status: string }; now: { status: string } }[] } | null
  executions?: FreshExecution[]
  warnings?: string[]
  guidance?: string[]
}

/** The text another AI client is given to continue: what to call first, and the handoff in short. */
export function continuationPrompt(repo: string, c: CheckpointDetail, latest: number) {
  const s = c.summary
  const list = (title: string, items: string[]) => items.length ? `\n${title}:\n${items.map((item) => `- ${item}`).join('\n')}` : ''
  return [
    `Continue FullRepo task ${c.taskRef} in repository "${repo}".`,
    '',
    `1. Call get_checkpoint with repo "${repo}" and taskRef "${c.taskRef}". Read freshness and warnings first: trust freshness over this summary, and never reset or discard changes to match it.`,
    `2. Objective: ${s.objective}`,
    `3. Next action: ${s.nextAction}`,
    list('Remaining', s.remaining) + list('Known failures and blockers', s.blockers) + list('Acceptance criteria', s.acceptanceCriteria),
    '',
    `After your next milestone, call save_checkpoint with expectedVersion ${latest}.`,
  ].join('\n').replace(/\n{3,}/g, '\n\n')
}

function List({ title, items, icon: Icon, tone, marks }: { title: string; items: string[]; icon: typeof CheckCircle2; tone: string; marks?: Set<string> }) {
  if (items.length === 0) return null
  return (
    <div>
      <h3 className="checkpoint-heading">{title} <span className="text-hint">{items.length}</span></h3>
      <ul className="checkpoint-list">
        {items.map((item, index) => (
          <li key={index}><Icon size={14} className={tone} aria-hidden /><span>{item}{marks?.has(item) && <span className="chip chip--accent ml-2">new</span>}</span></li>
        ))}
      </ul>
    </div>
  )
}

const listFields: { key: keyof Pick<CheckpointSummary, 'completed' | 'remaining' | 'blockers' | 'acceptanceCriteria'>; label: string }[] = [
  { key: 'completed', label: 'Completed' },
  { key: 'remaining', label: 'Remaining' },
  { key: 'blockers', label: 'Blockers' },
  { key: 'acceptanceCriteria', label: 'Acceptance criteria' },
]

/** What changed in the AI-written summary between two versions of a checkpoint. */
function VersionDiff({ from, to }: { from: CheckpointDetail; to: CheckpointDetail }) {
  const rows = listFields.map(({ key, label }) => {
    const before = new Set(from.summary[key])
    const after = new Set(to.summary[key])
    return { label, added: to.summary[key].filter((item) => !before.has(item)), removed: from.summary[key].filter((item) => !after.has(item)) }
  }).filter((row) => row.added.length || row.removed.length)
  const decisions = to.summary.decisions.filter((item) => !from.summary.decisions.some((old) => old.decision === item.decision))
  const objective = from.summary.objective !== to.summary.objective
  const next = from.summary.nextAction !== to.summary.nextAction
  if (!rows.length && !decisions.length && !objective && !next) return <p className="empty-note">The summary is the same in both versions.</p>
  return (
    <div className="panel-body stack" style={{ gap: 14 }}>
      {objective && <div><h3 className="checkpoint-heading">Objective changed</h3><p className="diff-line diff-line--del">{from.summary.objective}</p><p className="diff-line diff-line--add">{to.summary.objective}</p></div>}
      {next && <div><h3 className="checkpoint-heading">Next action changed</h3><p className="diff-line diff-line--del">{from.summary.nextAction}</p><p className="diff-line diff-line--add">{to.summary.nextAction}</p></div>}
      {rows.map((row) => (
        <div key={row.label}>
          <h3 className="checkpoint-heading">{row.label}</h3>
          {row.removed.map((item, index) => <p key={`r${index}`} className="diff-line diff-line--del">{item}</p>)}
          {row.added.map((item, index) => <p key={`a${index}`} className="diff-line diff-line--add">{item}</p>)}
        </div>
      ))}
      {decisions.length > 0 && <div><h3 className="checkpoint-heading">New decisions</h3>{decisions.map((item, index) => <p key={index} className="diff-line diff-line--add">{item.decision}: {item.reason}</p>)}</div>}
    </div>
  )
}

function FreshnessDetails({ repo, freshness, version }: { repo: string; freshness: Freshness; version: number }) {
  const commits = freshness.branch?.commits ?? []
  const differences = freshness.workspace?.differences ?? []
  const executions = freshness.executions ?? []
  return (
    <div className="panel-body stack" style={{ gap: 14 }}>
      <dl className="kv">
        <dt>Checked</dt><dd><time dateTime={freshness.checkedAt} title={fullDate(freshness.checkedAt)}>{timeAgo(freshness.checkedAt)}</time> by the server</dd>
        <dt>Version</dt><dd>{freshness.superseded ? <span className="text-warn">Version {freshness.latestVersion} is newer than this one ({version})</span> : `${version} is the latest`}</dd>
        {freshness.branch && <><dt>Branch</dt><dd><span className="mono">{freshness.branch.name}</span>: {freshness.branch.status}{freshness.branch.commitsSince ? `, ${freshness.branch.commitsSince} commits since` : ''}</dd></>}
        {freshness.defaultBranch && <><dt>{freshness.defaultBranch.name}</dt><dd>{freshness.defaultBranch.moved ? 'Moved since the checkpoint' : 'Unchanged'}</dd></>}
        {freshness.workspace && <><dt>Workspace</dt><dd>{freshness.workspace.changes === 'same' ? 'Same changes as at the checkpoint' : freshness.workspace.changes === 'changed' ? 'Changes differ from the checkpoint' : 'Could not be compared'}{freshness.workspace.reason ? ` · ${freshness.workspace.reason}` : ''}{freshness.workspace.baseCommitChanged ? ' · source commit changed' : ''}</dd></>}
      </dl>
      {commits.length > 0 && (
        <div>
          <h3 className="checkpoint-heading">Commits since the checkpoint</h3>
          <ul className="checkpoint-list">
            {commits.map((commit) => <li key={commit.id}><GitBranch size={13} className="text-muted" aria-hidden /><span><Link className="mono" href={commitUrl(repo, commit.id)}>{shortId(commit.id)}</Link> {commit.message} <span className="text-muted">· {timeAgo(commit.createdAt)}</span></span></li>)}
          </ul>
        </div>
      )}
      {differences.length > 0 && (
        <div>
          <h3 className="checkpoint-heading">Workspace files that differ</h3>
          <ul className="checkpoint-list">
            {differences.map((item) => <li key={item.path}><AlertTriangle size={13} className="text-warn" aria-hidden /><span><code className="mono">{item.path}</code> <span className="text-muted">{item.atCheckpoint.status} → {item.now.status}</span></span></li>)}
          </ul>
        </div>
      )}
      {executions.length > 0 && (
        <div>
          <h3 className="checkpoint-heading">Executions</h3>
          <ul className="checkpoint-list">
            {executions.map((item) => (
              <li key={item.id}>
                <SquareTerminal size={13} className="text-muted" aria-hidden />
                <span>
                  <Link className="mono" href={executionUrl(repo, item.id)}>{item.id}</Link>{' '}
                  {item.checkpointStatus && item.checkpointStatus !== item.status ? `${item.checkpointStatus} → ${item.status}` : item.status}
                  {item.startedAfterCheckpoint && <span className="chip chip--warn ml-2">started after</span>}
                  {item.advice && <span className="block text-muted">{item.advice}</span>}
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}
      {(freshness.guidance?.length ?? 0) > 0 && (
        <ul className="checkpoint-list">{freshness.guidance!.map((item, index) => <li key={index}><Info size={13} className="text-accent" aria-hidden /><span>{item}</span></li>)}</ul>
      )}
    </div>
  )
}

/** The handoff a new client would read: what the AI wrote, and what the server verified and checked now. */
/** Server-verified facts: beside the summary on wide screens, a closed section below it on phones. */
function MobileFacts({ children }: { children: ReactNode }) {
  const ref = useRef<HTMLDetailsElement>(null)
  useEffect(() => { if (ref.current && window.matchMedia('(max-width: 767px)').matches) ref.current.open = false }, [])
  return (
    <details ref={ref} className="checkpoint-facts" open aria-label="Checkpoint facts">
      <summary className="checkpoint-facts-summary">Server-verified facts: branch, head, workspace, device</summary>
      {children}
    </details>
  )
}

export function CheckpointPanel({ repo, taskRef, latestVersion }: { repo: string; taskRef: string; latestVersion: number }) {
  const [version, setVersion] = useState(latestVersion)
  const [compareWith, setCompareWith] = useState<number | null>(latestVersion > 1 ? latestVersion - 1 : null)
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
  const other = useQuery({
    queryKey: ['checkpoints', repo, 'detail', taskRef, compareWith],
    queryFn: () => api.checkpoint(repo, taskRef, compareWith!),
    enabled: compareWith !== null && compareWith !== version,
    retry: false,
  })
  const c = detail.data
  const verified = c?.verified as Verified | undefined
  const freshness = c?.freshness as Freshness | undefined
  const versionList = versions.data?.checkpoints.map((item) => item.version) ?? [latestVersion]

  return (
    <div className="stack" style={{ gap: 16 }}>
      <section className="panel" aria-labelledby="checkpoint-title">
        <header className="panel-header">
          <h2 id="checkpoint-title" className="panel-title"><History size={15} aria-hidden /> AI checkpoint</h2>
          <div className="flex items-center gap-2">
            {freshness && <FreshnessChip verdict={freshness.verdict} />}
            {latestVersion > 1 ? (
              <select className="select" style={{ minHeight: 28, fontSize: 12 }} aria-label="Checkpoint version" value={version}
                onChange={(event) => setVersion(Number(event.target.value))}>
                {versionList.map((item) => <option key={item} value={item}>Version {item}{item === latestVersion ? ' (latest)' : ''}</option>)}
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
              {(freshness?.warnings?.length ?? 0) > 0 && (
                <ul className="checkpoint-warnings" aria-label="Freshness warnings">
                  {freshness!.warnings!.map((warning, index) => <li key={index}><AlertTriangle size={14} aria-hidden />{warning}</li>)}
                </ul>
              )}
              <div className="checkpoint-columns">
                <List title="Remaining" items={c.summary.remaining} icon={CircleDashed} tone="text-warn" />
                <List title="Completed" items={c.summary.completed} icon={CheckCircle2} tone="text-good" />
              </div>
              <List title="Known failures and blockers" items={c.summary.blockers} icon={AlertTriangle} tone="text-bad" />
              <details className="checkpoint-more">
                <summary>Acceptance criteria, decisions and evidence</summary>
                <div className="stack" style={{ gap: 14, marginTop: 12 }}>
                  <List title="Acceptance criteria" items={c.summary.acceptanceCriteria} icon={ShieldCheck} tone="text-muted" />
                  {c.summary.decisions.length > 0 && (
                    <div>
                      <h3 className="checkpoint-heading">Decisions <span className="text-hint">{c.summary.decisions.length}</span></h3>
                      <dl className="checkpoint-decisions">
                        {c.summary.decisions.map((item, index) => <div key={index}><dt>{item.decision}</dt><dd>{item.reason}</dd></div>)}
                      </dl>
                    </div>
                  )}
                  {c.summary.evidence.length > 0 && (
                    <div>
                      <h3 className="checkpoint-heading">Evidence</h3>
                      <ul className="checkpoint-evidence">
                        {c.summary.evidence.map((item, index) => <li key={index}><span>{item.label}</span><code className="mono">{item.ref}</code></li>)}
                      </ul>
                    </div>
                  )}
                </div>
              </details>
            </div>
            <MobileFacts>
              <dl className="kv">
                <dt>Saved</dt><dd><time dateTime={c.createdAt} title={fullDate(c.createdAt)}>{timeAgo(c.createdAt)}</time></dd>
                <dt>By</dt><dd>{authorLabel(c.author)}</dd>
                {verified?.branch && <><dt>Branch</dt><dd><Link className="mono" href={treeUrl(repo, verified.branch.name)}>{verified.branch.name}</Link></dd></>}
                {verified?.branch?.head && <><dt>Head</dt><dd><Link className="mono" href={commitUrl(repo, verified.branch.head)}>{shortId(verified.branch.head)}</Link></dd></>}
                {verified?.workspace?.id && <><dt>Workspace</dt><dd><Link className="mono" href={workspaceUrl(repo, verified.workspace.id)}>{verified.workspace.id}</Link>{verified.workspace.backend && <span className="text-muted"> · {verified.workspace.backend}</span>}</dd></>}
                {verified?.workspace?.device?.name && <><dt>Device</dt><dd>{verified.workspace.device.name}</dd></>}
                {typeof verified?.workspace?.changes?.count === 'number' && <><dt>Changed files</dt><dd>{verified.workspace.changes.count}</dd></>}
                {(verified?.executions?.length ?? 0) > 0 && <><dt>Executions</dt><dd className="flex flex-col">{verified!.executions!.map((item) => <Link key={item.id} className="mono" href={executionUrl(repo, item.id)}>{item.id}</Link>)}</dd></>}
                <dt>Expires</dt><dd><time dateTime={c.expiresAt}>{fullDate(c.expiresAt)}</time></dd>
              </dl>
              <p className="checkpoint-provenance">
                The summary was written by the AI client and checked only for size and secrets. Branch, head, workspace, executions
                and freshness come from the server.
              </p>
            </MobileFacts>
          </div>
        )}
      </section>

      {c && (
        <Collapsible title={<><MessageSquareText size={15} aria-hidden /> Continue in another AI client</>}
          meta={<CopyButton text={continuationPrompt(repo, c, freshness?.latestVersion ?? latestVersion)} label="Copy continuation prompt" />}>
          <pre className="prompt-box" tabIndex={0} aria-label="Continuation prompt">{continuationPrompt(repo, c, freshness?.latestVersion ?? latestVersion)}</pre>
          <footer className="panel-footer">Paste into Claude, ChatGPT or any client connected to FullRepo through MCP. It names tools, not secrets.</footer>
        </Collapsible>
      )}

      {freshness && (
        <Collapsible title={<><ShieldCheck size={15} aria-hidden /> Freshness</>} meta={<FreshnessChip verdict={freshness.verdict} />}>
          <FreshnessDetails repo={repo} freshness={freshness} version={version} />
        </Collapsible>
      )}

      {latestVersion > 1 && c && (
        <Collapsible title={<><GitCompare size={15} aria-hidden /> Compare versions</>}
          meta={
            <select className="select" style={{ minHeight: 28, fontSize: 12 }} aria-label="Compare with version" value={compareWith ?? ''}
              onChange={(event) => setCompareWith(event.target.value ? Number(event.target.value) : null)}>
              {versionList.filter((item) => item !== version).map((item) => <option key={item} value={item}>with version {item}</option>)}
            </select>
          }>
          {compareWith === null || compareWith === version ? <p className="empty-note">Choose another version.</p>
            : other.isPending ? <div className="panel-body"><Skeleton label="Loading version" /></div>
            : other.isError ? <div className="panel-body"><ErrorBox error={other.error} /></div>
            : compareWith < version ? <VersionDiff from={other.data} to={c} /> : <VersionDiff from={c} to={other.data} />}
          <footer className="panel-footer">Compares the AI-written summaries: lines removed in red, added in green, older to newer.</footer>
        </Collapsible>
      )}
    </div>
  )
}
