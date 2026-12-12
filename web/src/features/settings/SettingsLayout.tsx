'use client'

import Link from 'next/link'
import { usePathname } from 'next/navigation'
import { Bot, CalendarClock, FolderLock, KeyRound, Settings, ShieldCheck, Tag, Users, Webhook } from 'lucide-react'
import { useRepoCtx } from '../../components/RepoLayout'
import { repoPath } from '../../lib/refs'
import { Box, Empty } from '../../components/ui'

export default function SettingsLayout({ children }: { children: React.ReactNode }) {
  const ctx = useRepoCtx()
  const base = `${repoPath(ctx.key)}/settings`
  const pathname = usePathname()
  const canManage = ctx.perms?.permissions.canManageRepo ?? true
  const onTokens = pathname.replace(/\/$/, '') === `${base}/task-tokens`
  if (ctx.perms && !canManage && !onTokens) {
    return (
      <Box>
        <Empty>
          You need the manage permission to change repository settings.{' '}
          <Link href={`${base}/task-tokens`}>View your task tokens</Link>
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
    { to: `${base}/automations`, label: 'Automations', icon: CalendarClock },
    { to: `${base}/webhooks`, label: 'Webhooks', icon: Webhook },
    tokensItem,
    { to: `${base}/releases`, label: 'Releases & integrations', icon: Tag },
  ]
  return (
    <div className="grid gap-6 lg:grid-cols-[190px_minmax(0,1fr)]">
      <nav aria-label="Settings" className="flex gap-1 overflow-x-auto lg:flex-col">
        {items.map(({ to, label, icon: Icon, end }: { to: string; label: string; icon: typeof Bot; end?: boolean }) => (
          <Link
            key={to}
            href={to}
            aria-current={(end ? pathname === to : pathname.startsWith(to)) ? 'page' : undefined}
            className={
              `flex shrink-0 items-center gap-2 rounded-md px-3 py-1.5 text-sm hover:bg-inset hover:no-underline ${
                (end ? pathname === to : pathname.startsWith(to)) ? 'bg-accent-soft font-semibold text-fg' : 'text-muted'
              }`
            }
          >
            <Icon className="h-4 w-4" aria-hidden />
            {label}
          </Link>
        ))}
        <span className="hidden items-center gap-2 px-3 py-1.5 text-xs text-muted lg:flex">
          <KeyRound className="h-3.5 w-3.5" aria-hidden />
          Personal tokens: account settings
        </span>
      </nav>
      <div className="min-w-0">
        {children}
      </div>
    </div>
  )
}
