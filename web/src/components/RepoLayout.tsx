'use client'

import { createContext, useContext } from 'react'
import type { ReactNode } from 'react'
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
  Network,
  Search,
  Settings,
  ListTodo,
  Tag,
  Box as BoxIcon,
  SquareTerminal,
} from 'lucide-react'
import type { EffectivePermission, Refs, RepositoryInfo } from '../lib/api'
import { usePermissions, useRefs, useRepo } from '../lib/queries'
import { commitsUrl, findingsUrl, repoPath, searchUrl, tasksUrl, PAGE_KEYS } from '../lib/refs'
import { WorkspaceFrame } from './AppShell'
import { ErrorBox, Skeleton } from './ui'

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
  const isSource = ['tree', 'blob', 'blame'].includes(section)

  if (info.isPending) return <WorkspaceFrame><Skeleton /></WorkspaceFrame>
  if (info.isError) return <WorkspaceFrame><ErrorBox error={info.error} /></WorkspaceFrame>

  const canManage = perms.data?.permissions.canManageRepo === true
  const tabs = [
    ...(PAGE_KEYS.has(repo) ? [] : [{ to: base, label: 'Overview', icon: LayoutGrid, on: section === '' }]),
    { to: `${base}/tree`, label: 'Code', icon: Code2, on: isSource },
    { to: `${base}/pulls`, label: 'Pull requests', icon: GitPullRequest, on: section === 'pulls' },
    ...(perms.data?.permissions.canRead
      ? [
          { to: tasksUrl(repo), label: 'Tasks', icon: ListTodo, on: section === 'tasks' },
          { to: findingsUrl(repo), label: 'Findings', icon: ClipboardList, on: section === 'findings' },
          { to: `${base}/automations`, label: 'Automations', icon: CalendarClock, on: section === 'automations' },
          { to: `${base}/workspaces`, label: 'Workspaces', icon: BoxIcon, on: section === 'workspaces' },
          { to: `${base}/executions`, label: 'Executions', icon: SquareTerminal, on: section === 'executions' },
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

  const pick = (...labels: string[]) => tabs.filter((tab) => labels.includes(tab.label))
  const groups = [
    { label: info.data.name, items: pick('Overview', 'Code', 'Commits', 'Branches', 'Search', 'Map') },
    { label: 'Collaboration', items: pick('Pull requests', 'Releases', 'Docs') },
    { label: 'AI & automation', items: pick('Tasks', 'Workspaces', 'Executions', 'Findings', 'Automations', 'AI activity') },
    { label: 'Administration', items: pick('Settings') },
  ].filter((group) => group.items.length)

  return (
    <RepoContext.Provider value={ctx}>
      <WorkspaceFrame bleed={section === 'tree' || section === 'blob'} groups={groups} repository={{
        key: repo, name: info.data.name, branch: info.data.defaultBranch,
        searchable: perms.data?.permissions.canRead === true,
      }}>
        {children}
      </WorkspaceFrame>
    </RepoContext.Provider>
  )
}
