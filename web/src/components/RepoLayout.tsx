'use client'

import { createContext, useContext } from 'react'
import type { ReactNode } from 'react'
import Link from 'next/link'
import { usePathname, useParams } from 'next/navigation'
import {
  Activity,
  LayoutGrid,
  CalendarClock,
  BookOpen,
  Code2,
  ClipboardList,
  GitBranch,
  GitCommitHorizontal,
  GitPullRequest,
  Lock,
  Network,
  Search,
  Globe,
  Settings,
  ListTodo,
  Tag,
} from 'lucide-react'
import type { EffectivePermission, Refs, RepositoryInfo } from '../lib/api'
import { usePermissions, useRefs, useRepo } from '../lib/queries'
import { commitsUrl, findingsUrl, repoPath, searchUrl, tasksUrl } from '../lib/refs'
import { WorkspaceFrame } from './AppShell'
import { Badge, ErrorBox, Skeleton } from './ui'

export interface RepoCtx {
  key: string
  info: RepositoryInfo
  refs: Refs | undefined
  refsLoading: boolean
  perms: EffectivePermission | undefined
}

const RepoContext = createContext<RepoCtx | null>(null)

export function useRepoCtx() {
  const context = useContext(RepoContext)
  if (!context) throw new Error('Repository context is unavailable')
  return context
}

export function RepoLayout({ children }: { children: ReactNode }) {
  const { repo } = useParams<{ repo: string }>()
  const pathname = usePathname()
  const info = useRepo(repo)
  const refs = useRefs(repo)
  const perms = usePermissions(repo)

  const base = repoPath(repo)
  const rest = pathname.slice(base.length)
  const section = rest.split('/')[1] ?? ''
  const isSource = ['tree', 'blob'].includes(section)
  const pilot = section === '' ? 'overview' : isSource ? 'source' : undefined

  if (info.isPending) return <WorkspaceFrame pilot={pilot}><Skeleton /></WorkspaceFrame>
  if (info.isError) return <WorkspaceFrame pilot={pilot}><ErrorBox error={info.error} /></WorkspaceFrame>

  const canManage = perms.data?.permissions.canManageRepo === true
  const tabs = [
    ...(pilot ? [
      { to: base, label: 'Overview', icon: LayoutGrid, on: section === '' },
      { to: `${base}/tree`, label: 'Source', icon: Code2, on: isSource },
    ] : [{ to: base, label: 'Code', icon: Code2, on: section === 'blame' }]),
    { to: `${base}/pulls`, label: 'Pull requests', icon: GitPullRequest, on: section === 'pulls' },
    ...(perms.data?.permissions.canRead
      ? [
          { to: tasksUrl(repo), label: 'Tasks', icon: ListTodo, on: section === 'tasks' },
          { to: findingsUrl(repo), label: 'Findings', icon: ClipboardList, on: section === 'findings' },
          { to: `${base}/automations`, label: 'Automations', icon: CalendarClock, on: section === 'automations' },
        ]
      : []),
    ...(perms.data?.permissions.canRead
      ? [{ to: searchUrl(repo, ''), label: 'Search', icon: Search, on: section === 'search' }]
      : []),
    ...(perms.data?.permissions.canRead
      ? [{ to: `${base}/map`, label: 'Map', icon: Network, on: section === 'map' }]
      : []),
    ...(perms.data?.permissions.canRead
      ? [{ to: `${base}/docs`, label: 'Docs', icon: BookOpen, on: section === 'docs' }]
      : []),
    {
      to: commitsUrl(repo, info.data.defaultBranch),
      label: 'Commits',
      icon: GitCommitHorizontal,
      on: ['commits', 'commit', 'compare'].includes(section),
    },
    { to: `${base}/branches`, label: 'Branches', icon: GitBranch, on: ['branches', 'tags'].includes(section) },
    { to: `${base}/releases`, label: 'Releases', icon: Tag, on: section === 'releases' },
    ...(canManage
      ? [{ to: `${base}/activity`, label: 'AI activity', icon: Activity, on: section === 'activity' }]
      : []),
    ...(canManage || perms.data?.permissions.canPush
      ? [{ to: canManage ? `${base}/settings` : `${base}/settings/task-tokens`, label: 'Settings', icon: Settings, on: section === 'settings' }]
      : []),
  ]

  const ctx: RepoCtx = {
    key: repo,
    info: info.data,
    refs: refs.data,
    refsLoading: refs.isPending,
    perms: perms.data,
  }

  const groups = pilot ? [
    { label: 'Repository', items: tabs.filter((tab) => ['Overview', 'Source', 'Search', 'Commits', 'Branches', 'Map'].includes(tab.label)) },
    { label: 'Review & delivery', items: tabs.filter((tab) => ['Pull requests', 'Releases', 'Tasks', 'Docs'].includes(tab.label)) },
    { label: 'AI workspace', items: tabs.filter((tab) => ['Findings', 'AI activity', 'Automations'].includes(tab.label)) },
    { label: 'Administration', items: tabs.filter((tab) => tab.label === 'Settings') },
  ].filter((group) => group.items.length) : [
    { label: 'Repository', items: tabs.filter((tab) => ['Code', 'Pull requests', 'Commits', 'Branches', 'Releases'].includes(tab.label)) },
    { label: 'Project', items: tabs.filter((tab) => ['Search', 'Map', 'Docs', 'Tasks', 'Findings', 'Automations'].includes(tab.label)) },
    { label: 'Administration', items: tabs.filter((tab) => ['AI activity', 'Settings'].includes(tab.label)) },
  ].filter((group) => group.items.length)
  const visibility = info.data.privateRepo ? 'Private' : 'Public'
  const Visibility = info.data.privateRepo ? Lock : Globe

  return (
    <RepoContext.Provider value={ctx}>
      <WorkspaceFrame pilot={pilot} groups={groups} repository={{
        key: repo, name: info.data.name, branch: info.data.defaultBranch,
        searchable: perms.data?.permissions.canRead === true,
      }}>
        {!pilot && <div className="repo-heading">
          <div className="flex min-w-0 flex-wrap items-center gap-2.5">
            <div className="repo-mark"><Code2 size={19} aria-hidden /></div>
            <Link href={base} className="repo-name" title={info.data.ownerUid}>{info.data.name}</Link>
            <Badge><Visibility size={12} aria-hidden />{visibility}</Badge>
          </div>
          {info.data.description && <p className="mt-2 max-w-3xl text-muted">{info.data.description}</p>}
        </div>}
        {children}
      </WorkspaceFrame>
    </RepoContext.Provider>
  )
}
