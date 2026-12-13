'use client'

import Link from 'next/link'
import { useRouter } from 'next/navigation'
import { useQuery } from '@tanstack/react-query'
import {
  Activity, ArrowRight, ArrowUpRight, BookOpen, Bot, Code2, GitBranch, GitCommitHorizontal, GitPullRequest,
  Globe, History, ListTodo, Lock, Plug, ScanLine, Tag,
} from 'lucide-react'
import { api } from '../lib/api'
import { fullDate, shortId, timeAgo } from '../lib/format'
import { blobUrl, commitsUrl, commitUrl, docsUrl, findingsUrl, repoPath, tasksUrl, treeUrl } from '../lib/refs'
import { FileGlyph } from '../components/FileGlyph'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Empty, ErrorBox, PageHeader, Skeleton, Stat } from '../components/ui'
import { EmptyRepo, Readme } from './TreePage'

const day = (date: Date) => date.toISOString().slice(0, 10)
const firstLine = (message: string | null) => (message ?? '').split('\n')[0]

/** The last 30 UTC calendar days, today included. */
function period() {
  const to = new Date()
  const from = new Date(to.getTime() - 29 * 86_400_000)
  return { from: day(from), to: day(to) }
}

export default function RepoOverview() {
  const { key, info, refs, refsLoading, perms } = useRepoCtx()
  const router = useRouter()
  const refName = info.defaultBranch
  const base = repoPath(key)
  const canRead = perms?.permissions.canRead === true
  const empty = !!refs && Object.keys(refs.branches).length === 0
  const range = period()
  const tree = useQuery({
    queryKey: ['tree', key, refName, ''],
    queryFn: () => api.tree(key, refName, ''),
    enabled: !refsLoading && !empty,
  })
  const history = useQuery({
    queryKey: ['commits', key, refName, 'overview'],
    queryFn: () => api.commits(key, refName, 6),
    enabled: !refsLoading && !empty,
  })
  const stats = useQuery({
    queryKey: ['stats', key, range.from, range.to],
    queryFn: () => api.getStats(key, range.from, range.to),
    enabled: canRead,
    retry: false,
  })
  const checkpoints = useQuery({
    queryKey: ['checkpoints', key, 'latest'],
    queryFn: () => api.checkpoints(key, { limit: 5 }),
    enabled: canRead,
    retry: false,
  })
  const entries = tree.data?.entries ?? []
  const branchCount = Object.keys(refs?.branches ?? {}).length
  const tagCount = Object.keys(refs?.tags ?? {}).length
  const Visibility = info.privateRepo ? Lock : Globe
  const s = stats.data
  const aiShare = s && s.commits.total > 0 ? Math.round((s.commits.ai / s.commits.total) * 100) : null
  const latest = history.data?.commits[0]

  const aiLinks = [
    { title: 'Connect an AI client', detail: 'Repository access through MCP', href: '/connect', icon: Plug },
    ...(canRead ? [
      { title: 'Project context', detail: 'Architecture and guidance for agents', href: docsUrl(key, 'context'), icon: BookOpen },
      { title: 'Findings', detail: 'Review issues reported on this code', href: findingsUrl(key), icon: ScanLine },
    ] : []),
    ...(perms?.permissions.canManageRepo ? [
      { title: 'AI activity', detail: 'Agent actions, tokens and blocks', href: `${base}/activity`, icon: Activity },
    ] : []),
  ]

  return (
    <>
      <PageHeader
        eyebrow={<><span className="chip"><Visibility size={11} aria-hidden />{info.privateRepo ? 'Private' : 'Public'}</span><span className="mono">{key}</span></>}
        title={info.name}
        subtitle={info.description || undefined}
        actions={<>
          <Link className="button" href={commitsUrl(key, refName)}><History size={15} aria-hidden /> History</Link>
          <Link className="button button--primary" href={treeUrl(key, refName)}><Code2 size={15} aria-hidden /> Browse code</Link>
        </>}
      />

      {canRead && (
        <div className="stat-strip" aria-label="Last 30 days">
          <Stat icon={GitCommitHorizontal} label="Commits · 30 days" value={stats.isError ? '—' : s?.commits.total}
            meta={s && (aiShare === null ? 'No commits in this period' : `${aiShare}% by AI clients`)} href={commitsUrl(key, refName)} />
          <Stat icon={GitPullRequest} label="Open pull requests" value={stats.isError ? '—' : s?.pulls.openNow}
            meta={s && `${s.pulls.merged} merged in 30 days`} href={`${base}/pulls`} />
          <Stat icon={ScanLine} label="Open findings" value={stats.isError ? '—' : s?.findings.openNow}
            meta={s && (s.findings.blockingNow > 0 ? `${s.findings.blockingNow} blocking merges` : 'None blocking')} href={findingsUrl(key)} />
          <Stat icon={ListTodo} label="AI tasks · 30 days" value={stats.isError ? '—' : s?.tasks.started}
            meta={s && `${s.tasks.finished.done} done · ${s.tasks.finished.failed} failed`} href={tasksUrl(key)} />
        </div>
      )}

      <div className="split section">
        <div className="stack">
          <div className="toolbar" style={{ marginBottom: 0 }}>
            <RefSelector refs={refs} current={refName} onSelect={(ref) => router.push(treeUrl(key, ref))} />
            {refs && <>
              <Link className="link-quiet" href={`${base}/branches`}><GitBranch size={14} aria-hidden /> {branchCount} {branchCount === 1 ? 'branch' : 'branches'}</Link>
              <Link className="link-quiet" href={`${base}/tags`}><Tag size={14} aria-hidden /> {tagCount} {tagCount === 1 ? 'tag' : 'tags'}</Link>
            </>}
          </div>
          {empty ? <EmptyRepo repo={key} /> : (
            <section className="panel" aria-labelledby="files-title">
              <header className="panel-header">
                <h2 id="files-title" className="panel-title"><Code2 size={15} aria-hidden /> Files</h2>
                <Link className="link-quiet" href={treeUrl(key, refName)}>Open explorer <ArrowUpRight size={13} aria-hidden /></Link>
              </header>
              {latest && (
                <div className="latest-line">
                  <span className="mark mark--xs">{(latest.authorName ?? latest.authorUid ?? '?').slice(0, 1).toUpperCase()}</span>
                  <span className="font-medium">{latest.authorName ?? latest.authorUid}</span>
                  <Link className="latest-line-message" href={commitUrl(key, latest.id)} title={firstLine(latest.message)}>{firstLine(latest.message)}</Link>
                  <span className="mono text-muted">{shortId(latest.id)}</span>
                  <time className="text-muted" dateTime={latest.timestamp ?? undefined} title={fullDate(latest.timestamp)}>{timeAgo(latest.timestamp)}</time>
                </div>
              )}
              {refsLoading || tree.isPending ? <div className="panel-body"><Skeleton label="Loading files" /></div> : tree.isError ? <ErrorBox error={tree.error} /> : entries.length === 0 ? (
                <Empty>This repository is empty.</Empty>
              ) : (
                <ul className="overview-files">
                  {entries.slice(0, 12).map((entry) => (
                    <li key={entry.path}>
                      <Link href={entry.type === 'DIR' ? treeUrl(key, refName, entry.path) : blobUrl(key, refName, entry.path)} prefetch={false}>
                        <FileGlyph path={entry.path} folder={entry.type === 'DIR'} />
                        <span className="truncate">{entry.name}</span>
                        <ArrowUpRight size={13} className="file-open" aria-hidden />
                      </Link>
                    </li>
                  ))}
                  {entries.length > 12 && (
                    <li><Link href={treeUrl(key, refName)} className="text-muted">{entries.length - 12} more in the explorer</Link></li>
                  )}
                </ul>
              )}
            </section>
          )}
          <Readme repo={key} refName={refName} entries={entries} />
        </div>

        <div className="stack">
          {canRead && (
            <section className="panel" aria-labelledby="handoff-title">
              <header className="panel-header">
                <h2 id="handoff-title" className="panel-title"><Bot size={15} aria-hidden /> Tasks &amp; checkpoints</h2>
                <Link className="link-quiet" href={tasksUrl(key)}>All tasks <ArrowRight size={13} aria-hidden /></Link>
              </header>
              {checkpoints.isPending ? <div className="panel-body"><Skeleton label="Loading checkpoints" /></div> : checkpoints.isError ? (
                <p className="empty-note">{(checkpoints.error as Error).message}</p>
              ) : checkpoints.data.checkpoints.length === 0 ? (
                <p className="empty-note"><strong>No checkpoints yet</strong>An AI client saves one so another client can continue its task.</p>
              ) : (
                <ul className="row-list">
                  {checkpoints.data.checkpoints.map((checkpoint) => (
                    <li key={checkpoint.id}>
                      <Link className="row-item" href={tasksUrl(key, checkpoint.taskRef)} prefetch={false}>
                        <div className="grow">
                          <div className="row-title"><span className="mono">{checkpoint.taskRef}</span><span className="chip chip--mono">v{checkpoint.version}</span></div>
                          {checkpoint.summary.nextAction && <p className="row-meta"><span className="truncate">Next: {checkpoint.summary.nextAction}</span></p>}
                          <div className="row-meta">
                            {checkpoint.branch && <span className="mono"><GitBranch size={12} aria-hidden />{checkpoint.branch}</span>}
                            <span>{checkpoint.summary.remaining} remaining</span>
                            <time dateTime={checkpoint.createdAt} title={fullDate(checkpoint.createdAt)}>{timeAgo(checkpoint.createdAt)}</time>
                          </div>
                        </div>
                      </Link>
                    </li>
                  ))}
                </ul>
              )}
            </section>
          )}

          <section className="panel" aria-labelledby="recent-title">
            <header className="panel-header">
              <h2 id="recent-title" className="panel-title"><GitCommitHorizontal size={15} aria-hidden /> Recent commits</h2>
              <Link className="link-quiet" href={commitsUrl(key, refName)}>History <ArrowRight size={13} aria-hidden /></Link>
            </header>
            {empty ? <p className="empty-note">No commits yet.</p> : history.isPending ? <div className="panel-body"><Skeleton label="Loading commits" /></div> : history.isError ? <ErrorBox error={history.error} /> : (
              <ul className="row-list">
                {history.data.commits.map((commit) => (
                  <li key={commit.id}>
                    <Link className="row-item" href={commitUrl(key, commit.id)} prefetch={false}>
                      <div className="grow">
                        <div className="row-title"><span>{firstLine(commit.message) || 'No message'}</span></div>
                        <div className="row-meta">
                          <span className="mono">{shortId(commit.id)}</span>
                          <span>{commit.authorName ?? commit.authorUid}</span>
                          <time dateTime={commit.timestamp ?? undefined} title={fullDate(commit.timestamp)}>{timeAgo(commit.timestamp)}</time>
                        </div>
                      </div>
                    </Link>
                  </li>
                ))}
              </ul>
            )}
          </section>

          <section className="panel" aria-labelledby="ai-title">
            <header className="panel-header"><h2 id="ai-title" className="panel-title"><Bot size={15} aria-hidden /> AI workspace</h2></header>
            <ul className="row-list">
              {aiLinks.map(({ title, detail, href, icon: Icon }) => (
                <li key={href}>
                  <Link className="row-item" href={href}>
                    <span className="mark mark--accent"><Icon size={15} aria-hidden /></span>
                    <div className="grow"><div className="row-title"><span>{title}</span></div><div className="row-meta"><span>{detail}</span></div></div>
                    <ArrowRight size={14} className="text-hint" aria-hidden />
                  </Link>
                </li>
              ))}
            </ul>
          </section>
        </div>
      </div>
    </>
  )
}
