'use client'

import Link from 'next/link'
import { useRouter } from 'next/navigation'
import { useQuery } from '@tanstack/react-query'
import { Activity, ArrowRight, ArrowUpRight, BookOpen, Code2, GitBranch, Globe, History, Lock, ScanLine, Sparkles, Tag } from 'lucide-react'
import { api } from '../lib/api'
import { blobUrl, commitsUrl, docsUrl, findingsUrl, repoPath, treeUrl } from '../lib/refs'
import { LatestCommit } from '../components/codeParts'
import { FileGlyph } from '../components/FileGlyph'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Empty, ErrorBox, Skeleton } from '../components/ui'
import { EmptyRepo, Readme } from './TreePage'

export default function RepoOverview() {
  const { key, info, refs, refsLoading, perms } = useRepoCtx()
  const router = useRouter()
  const refName = info.defaultBranch
  const base = repoPath(key)
  const empty = !!refs && Object.keys(refs.branches).length === 0
  const tree = useQuery({
    queryKey: ['tree', key, refName, ''],
    queryFn: () => api.tree(key, refName, ''),
    enabled: !refsLoading && !empty,
  })
  const entries = tree.data?.entries ?? []
  const branchCount = Object.keys(refs?.branches ?? {}).length
  const tagCount = Object.keys(refs?.tags ?? {}).length
  const Visibility = info.privateRepo ? Lock : Globe
  const aiLinks = [
    ...(perms?.permissions.canRead ? [
      { title: 'Project context', detail: 'Architecture and repository guidance', href: docsUrl(key, 'context'), icon: BookOpen },
      { title: 'Findings', detail: 'Review issues reported against this code', href: findingsUrl(key), icon: ScanLine },
    ] : []),
    ...(perms?.permissions.canManageRepo ? [
      { title: 'AI activity', detail: 'Inspect agent actions and access', href: `${base}/activity`, icon: Activity },
    ] : []),
  ]

  return (
    <div className="pilot-content overview-page">
      <header className="overview-heading">
        <div className="overview-identity">
          <div className="overview-glyph"><Code2 size={25} aria-hidden /></div>
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
              <h1 className="workbench-title">{info.name}</h1>
              <span className="pilot-badge"><Visibility size={12} aria-hidden /> {info.privateRepo ? 'Private' : 'Public'}</span>
            </div>
            {info.description && <p>{info.description}</p>}
          </div>
        </div>
        <div className="overview-actions">
          <Link className="pilot-button" href={commitsUrl(key, refName)}><History size={15} aria-hidden /> History</Link>
          <Link className="pilot-button pilot-button--primary" href={treeUrl(key, refName)}>
            <Code2 size={16} aria-hidden /> Browse source <ArrowRight size={15} aria-hidden />
          </Link>
        </div>
      </header>

      <div className="overview-refline">
        <RefSelector refs={refs} current={refName} onSelect={(ref) => router.push(treeUrl(key, ref))} />
        {refs && <div className="overview-refs">
          <Link href={`${base}/branches`}><GitBranch size={14} aria-hidden /> {branchCount} {branchCount === 1 ? 'branch' : 'branches'}</Link>
          <Link href={`${base}/tags`}><Tag size={14} aria-hidden /> {tagCount} {tagCount === 1 ? 'tag' : 'tags'}</Link>
        </div>}
      </div>
      <div className="overview-grid">
        <section className="min-w-0" aria-label="Repository snapshot">
          {empty ? <EmptyRepo repo={key} /> : (
            <div className="overview-surface">
              <header className="overview-section-title">
                <h2>Root files</h2>
                <Link href={treeUrl(key, refName)}>Open explorer <ArrowUpRight size={14} aria-hidden /></Link>
              </header>
              {!refsLoading && <LatestCommit repo={key} refName={refName} path="" showHistory={false} />}
              {refsLoading || tree.isPending ? <Skeleton label="Loading root files" /> : tree.isError ? <ErrorBox error={tree.error} /> : entries.length === 0 ? (
                <Empty>This repository is empty.</Empty>
              ) : (
                <ul className="overview-files">
                  {entries.slice(0, 8).map((entry) => (
                    <li key={entry.path}>
                      <Link href={entry.type === 'DIR' ? treeUrl(key, refName, entry.path) : blobUrl(key, refName, entry.path)} prefetch={false}>
                        <FileGlyph path={entry.path} folder={entry.type === 'DIR'} />
                        <span className="truncate">{entry.name}</span>
                        <ArrowUpRight size={13} className="file-open" aria-hidden />
                      </Link>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
          <Readme repo={key} refName={refName} entries={entries} />
        </section>
        <aside className="overview-ai" aria-labelledby="overview-ai-title">
          <div className="overview-ai-heading">
            <span><Sparkles size={18} aria-hidden /></span>
            <div><h2 id="overview-ai-title">AI workspace</h2><p>Context and review for coding agents</p></div>
          </div>
          <Link className="ai-connect" href="/connect">
            <span><strong>Connect an AI client</strong><small>Set up repository access through MCP</small></span>
            <ArrowUpRight size={15} aria-hidden />
          </Link>
          {aiLinks.map(({ title, detail, href, icon: Icon }) => (
            <Link className="overview-ai-link" key={href} href={href}>
              <Icon size={16} aria-hidden />
              <span><strong>{title}</strong><small>{detail}</small></span>
              <ArrowRight size={14} aria-hidden />
            </Link>
          ))}
        </aside>
      </div>
    </div>
  )
}
