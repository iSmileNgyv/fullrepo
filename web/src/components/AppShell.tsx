'use client'

import { repoHome } from '../lib/refs'
import { useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import Image from 'next/image'
import Link from 'next/link'
import { usePathname } from 'next/navigation'
import * as Dialog from '@radix-ui/react-dialog'
import { Box as BoxIcon, ChevronRight, Cpu, Download, History, LayoutDashboard, ListTodo, LogOut, Menu, Moon, PanelLeft, Plug, SquareTerminal, Sun, X } from 'lucide-react'
import { useTheme } from 'next-themes'
import { logoutUrl } from '../lib/api'
import { useSelf } from '../lib/queries'
import logo from '../assets/logo.png'
import { Avatar, ErrorBox, Skeleton } from './ui'
import { QuickSearch } from './QuickSearch'

export function Brand() {
  return (
    <span className="brand">
      <Image src={logo} alt="" width={28} height={28} className="rounded-md" />
      <span>FullRepo</span>
    </span>
  )
}

export function ThemeToggle() {
  const { theme, setTheme } = useTheme()
  return (
    <button
      type="button"
      className="icon-button theme-toggle"
      aria-label="Toggle color theme"
      title="Toggle color theme"
      onClick={() => setTheme(theme === 'light' ? 'dark' : theme === 'dark' ? 'system' : 'light')}
    >
      <Sun className="theme-sun" size={16} aria-hidden />
      <Moon className="theme-moon" size={16} aria-hidden />
    </button>
  )
}

export function WorkspaceFrame({ children, groups, repository, bleed = false }: {
  children: ReactNode
  /** Full-width content without page padding: the source explorer. */
  bleed?: boolean
  groups?: { label: string; items: NavItem[] }[]
  repository?: { key: string; name: string; branch: string; searchable: boolean }
}) {
  const self = useSelf()
  const pathname = usePathname()
  const [collapsed, setCollapsed] = useState(false)
  useEffect(() => {
    // A stored choice wins; otherwise tablets start with the icon rail so content keeps its width.
    let stored: string | null = null
    try { stored = localStorage.getItem('fullrepo-sidebar') } catch { /* storage unavailable */ }
    setCollapsed(stored ? stored === 'collapsed' : window.matchMedia('(min-width: 768px) and (max-width: 1279px)').matches)
  }, [])
  const [mobileOpen, setMobileOpen] = useState(false)
  const name = self.data?.displayName || self.data?.email
  const at = (path: string) => pathname === path || pathname.startsWith(`${path}/`)
  const global = globalNavigation(at)
  const workspace = global.flatMap((group) => group.items)
  const current = groups?.flatMap((group) => group.items).find((item) => item.on) ?? (repository ? undefined : workspace.find((item) => item.on))
  const navigation = [...global, ...(groups ?? [])]
  const sidebar = (
    <>
      <Link href="/" className="sidebar-brand" onClick={() => setMobileOpen(false)}>
        <Brand />
      </Link>
      <nav aria-label="Workspace navigation" className="sidebar-scroll">
        {navigation.map((group) => (
          <div key={group.label} className="sidebar-group">
            <div className="sidebar-label">{group.label}</div>
            {group.items.map(({ label, to, icon: Icon, on }) => (
              <Link key={label} href={to} prefetch={false} title={label} aria-label={label} aria-current={on ? 'page' : undefined} className="sidebar-link" onClick={() => setMobileOpen(false)}>
                <Icon size={16} aria-hidden />
                <span>{label}</span>
              </Link>
            ))}
          </div>
        ))}
      </nav>
      <div className="sidebar-account">
        {name && <Avatar name={name} />}
        <span className="truncate" title={name}>{name}</span>
        <a className="icon-button" href={logoutUrl()} title="Sign out" aria-label="Sign out"><LogOut size={15} /></a>
      </div>
    </>
  )
  return (
    <div className="workspace-frame workbench" data-collapsed={collapsed}>
      <a href="#workspace-main" className="skip-link">Skip to content</a>
      <aside className="desktop-sidebar">{sidebar}</aside>
      <div className="min-w-0">
        <header className="workspace-bar">
          <Dialog.Root open={mobileOpen} onOpenChange={setMobileOpen}>
            <Dialog.Trigger asChild>
              <button className="icon-button mobile-nav" aria-label="Open navigation"><Menu size={18} /></button>
            </Dialog.Trigger>
            <Dialog.Portal>
              <Dialog.Overlay className="dialog-overlay" />
              <Dialog.Content className="mobile-sidebar">
                <Dialog.Title className="sr-only">Workspace navigation</Dialog.Title>
                <Dialog.Description className="sr-only">Choose a workspace or repository page.</Dialog.Description>
                <Dialog.Close className="icon-button absolute right-3 top-3" aria-label="Close navigation"><X size={18} /></Dialog.Close>
                {sidebar}
              </Dialog.Content>
            </Dialog.Portal>
          </Dialog.Root>
          <button
            type="button"
            className="icon-button desktop-nav"
            aria-label={collapsed ? 'Expand sidebar' : 'Collapse sidebar'}
            onClick={() => {
              const next = !collapsed
              setCollapsed(next)
              try { localStorage.setItem('fullrepo-sidebar', next ? 'collapsed' : 'expanded') } catch { /* storage unavailable */ }
            }}
          ><PanelLeft size={17} /></button>
          <div className="workspace-crumb">
            {repository ? (
              <>
                <Link href="/" className="hidden text-muted sm:inline">Dashboard</Link>
                <ChevronRight size={14} className="hidden text-muted sm:inline" aria-hidden />
                <Link href={repoHome(repository.key)} className="truncate font-medium text-fg">{repository.name}</Link>
                {current && <><ChevronRight size={14} className="text-muted" aria-hidden /><span className="truncate text-muted">{current.label}</span></>}
              </>
            ) : <span>{current?.label ?? 'Dashboard'}</span>}
          </div>
          <QuickSearch repository={repository?.searchable ? repository : undefined} commands={[...workspace, ...(groups?.flatMap((group) => group.items) ?? [])]} />
          <ThemeToggle />
        </header>
        <main id="workspace-main" className="workspace-main"><div className={bleed ? 'page page--bleed' : 'page'}>{children}</div></main>
      </div>
    </div>
  )
}

/** Account-wide pages, reachable from every page without choosing a repository first. */
function globalNavigation(at: (path: string) => boolean): { label: string; items: NavItem[] }[] {
  return [
    { label: 'Workspace', items: [{ to: '/', label: 'Dashboard', icon: LayoutDashboard, on: at('/') }] },
    { label: 'Runtime', items: [
      { to: '/devices', label: 'Devices', icon: Cpu, on: at('/devices') },
      { to: '/workspaces', label: 'Workspaces', icon: BoxIcon, on: at('/workspaces') },
      { to: '/executions', label: 'Executions', icon: SquareTerminal, on: at('/executions') },
    ] },
    { label: 'AI work', items: [
      { to: '/tasks', label: 'Tasks', icon: ListTodo, on: at('/tasks') },
      { to: '/checkpoints', label: 'Checkpoints', icon: History, on: at('/checkpoints') },
      { to: '/connect', label: 'AI connections', icon: Plug, on: at('/connect') },
    ] },
    { label: 'Distribution', items: [{ to: '/downloads', label: 'Downloads', icon: Download, on: at('/downloads') }] },
  ]
}

export interface NavItem {
  to: string
  label: string
  icon: typeof LayoutDashboard
  on: boolean
}

/** Rust remains responsible for authentication. The API client handles login redirects on 401. */
export function AppShell({ children }: { children: ReactNode }) {
  const self = useSelf()
  if (self.isPending) return <WorkspaceFrame><Skeleton /></WorkspaceFrame>
  if (self.isError) return <WorkspaceFrame><ErrorBox error={self.error} /></WorkspaceFrame>
  return children
}
