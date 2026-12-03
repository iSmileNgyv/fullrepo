import { Link, Outlet, useLocation, useOutletContext, useParams } from 'react-router-dom'
import {
  Activity,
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
import { QuickSearch } from './QuickSearch'
import { Badge, ErrorBox, Spinner } from './ui'

export interface RepoCtx {
  key: string
  info: RepositoryInfo
  refs: Refs | undefined
  refsLoading: boolean
  perms: EffectivePermission | undefined
}

export const useRepoCtx = () => useOutletContext<RepoCtx>()

export function RepoLayout() {
  const { repo = '' } = useParams()
  const { pathname } = useLocation()
  const info = useRepo(repo)
  const refs = useRefs(repo)
  const perms = usePermissions(repo)

  if (info.isPending) return <Spinner />
  if (info.isError) return <ErrorBox error={info.error} />

  const base = repoPath(repo)
  const rest = pathname.slice(base.length)
  const section = rest.split('/')[1] ?? ''
  const canManage = perms.data?.permissions.canManageRepo === true
  const tabs = [
    { to: base, label: 'Code', icon: Code2, on: ['', 'tree', 'blob', 'blame'].includes(section) },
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

  return (
    <div>
      <div className="border-b border-line bg-subtle">
        <div className="mx-auto max-w-[1280px] px-4 pt-4">
          <div className="mb-3 flex flex-wrap items-center gap-2">
            <Link
              to={base}
              className="text-xl font-semibold text-fg hover:no-underline"
              title={info.data.ownerUid}
            >
              {info.data.name}
            </Link>
            <Badge>
              {info.data.privateRepo ? (
                <Lock className="mr-1 h-3 w-3" aria-hidden />
              ) : (
                <Globe className="mr-1 h-3 w-3" aria-hidden />
              )}
              {info.data.privateRepo ? 'Private' : 'Public'}
            </Badge>
            {perms.data?.permissions.canRead && <QuickSearch repo={repo} defaultBranch={info.data.defaultBranch} />}
          </div>
          {info.data.description && <p className="mb-3 text-muted">{info.data.description}</p>}
          <nav className="-mb-px flex gap-1 overflow-x-auto" aria-label="Repository">
            {tabs.map(({ to, label, icon: Icon, on }) => (
              <Link
                key={label}
                to={to}
                aria-current={on ? 'page' : undefined}
                className={`flex shrink-0 items-center gap-1.5 border-b-2 px-3 py-2 text-sm hover:bg-inset hover:no-underline ${
                  on ? 'border-accent font-semibold text-fg' : 'border-transparent text-muted'
                }`}
              >
                <Icon className="h-4 w-4" aria-hidden />
                {label}
              </Link>
            ))}
          </nav>
        </div>
      </div>
      <main className="mx-auto max-w-[1280px] px-4 py-4">
        <Outlet context={ctx} />
      </main>
    </div>
  )
}
