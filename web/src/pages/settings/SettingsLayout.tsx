import { NavLink, Outlet, useLocation } from 'react-router-dom'
import { Bot, FolderLock, KeyRound, Settings, ShieldCheck, Tag, Users, Webhook } from 'lucide-react'
import { useRepoCtx } from '../../components/RepoLayout'
import { repoPath } from '../../lib/refs'
import { Box, Empty } from '../../components/ui'

export default function SettingsLayout() {
  const ctx = useRepoCtx()
  const base = `${repoPath(ctx.key)}/settings`
  const { pathname } = useLocation()
  const canManage = ctx.perms?.permissions.canManageRepo ?? true
  const canPush = ctx.perms?.permissions.canPush ?? true
  const onTokens = pathname.replace(/\/$/, '') === `${base}/task-tokens`
  if (ctx.perms && !canManage && !(canPush && onTokens)) {
    return (
      <Box>
        <Empty>
          You need the manage permission to change repository settings.
          {canPush && (
            <>
              {' '}
              <NavLink to={`${base}/task-tokens`}>Task tokens</NavLink> are available with push access.
            </>
          )}
        </Empty>
      </Box>
    )
  }
  const tokensItem = { to: `${base}/task-tokens`, label: 'Task tokens', icon: Bot }
  const items = !canManage ? [tokensItem] : [
    { to: base, label: 'General', icon: Settings, end: true },
    { to: `${base}/members`, label: 'Members', icon: Users },
    ...(ctx.perms?.permissions.canManageRepo ? [{ to: `${base}/rules`, label: 'Rules', icon: ShieldCheck }] : []),
    { to: `${base}/protected-paths`, label: 'Protected paths', icon: FolderLock },
    { to: `${base}/webhooks`, label: 'Webhooks', icon: Webhook },
    tokensItem,
    { to: `${base}/releases`, label: 'Releases & integrations', icon: Tag },
  ]
  return (
    <div className="grid gap-6 md:grid-cols-[220px_1fr]">
      <nav aria-label="Settings" className="flex gap-1 overflow-x-auto md:flex-col">
        {items.map(({ to, label, icon: Icon, end }: { to: string; label: string; icon: typeof Bot; end?: boolean }) => (
          <NavLink
            key={to}
            to={to}
            end={end}
            className={({ isActive }) =>
              `flex shrink-0 items-center gap-2 rounded-md px-3 py-1.5 text-sm hover:bg-inset hover:no-underline ${
                isActive ? 'bg-inset font-semibold text-fg' : 'text-muted'
              }`
            }
          >
            <Icon className="h-4 w-4" aria-hidden />
            {label}
          </NavLink>
        ))}
        <span className="hidden items-center gap-2 px-3 py-1.5 text-xs text-muted md:flex">
          <KeyRound className="h-3.5 w-3.5" aria-hidden />
          Personal tokens: account settings
        </span>
      </nav>
      <div className="min-w-0">
        <Outlet context={ctx} />
      </div>
    </div>
  )
}
