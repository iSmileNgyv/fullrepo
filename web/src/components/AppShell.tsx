'use client'

import { useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import Image from 'next/image'
import Link from 'next/link'
import { usePathname } from 'next/navigation'
import * as Dialog from '@radix-ui/react-dialog'
import { BookMarked, ChevronRight, Layers3, LogOut, Menu, Moon, PanelLeft, Plug, Sparkles, Sun, X } from 'lucide-react'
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

export function WorkspaceFrame({ children, groups, repository, pilot }: {
  children: ReactNode
  pilot?: 'catalog' | 'overview' | 'source'
  groups?: { label: string; items: NavItem[] }[]
  repository?: { key: string; name: string; branch: string; searchable: boolean }
}) {
  const self = useSelf()
  const pathname = usePathname()
  const [collapsed, setCollapsed] = useState(false)
  useEffect(() => {
    try { setCollapsed(localStorage.getItem('fullrepo-sidebar') === 'collapsed') } catch { /* storage unavailable */ }
  }, [])
  const [mobileOpen, setMobileOpen] = useState(false)
  const name = self.data?.displayName || self.data?.email
  const current = groups?.flatMap((group) => group.items).find((item) => item.on)
  const workspace = [
    { to: '/', label: 'Repositories', icon: BookMarked, on: pathname === '/' },
    { to: '/connect', label: 'Connect AI', icon: pilot ? Sparkles : Plug, on: pathname === '/connect' },
  ]
  const navigation = [{ label: 'Workspace', items: workspace }, ...(groups ?? [])]
  const sidebar = (
    <>
      <Link href="/" className="sidebar-brand" onClick={() => setMobileOpen(false)}>
        {pilot ? <span className="brand workbench-brand"><span className="workbench-emblem"><Layers3 size={18} strokeWidth={2} aria-hidden /></span><span>FullRepo</span></span> : <Brand />}
      </Link>
      <nav aria-label="Workspace navigation" className="sidebar-scroll">
        {navigation.map((group) => (
          <div key={group.label} className="sidebar-group">
            <div className="sidebar-label">{group.label}</div>
            {group.items.map(({ label, to, icon: Icon, on }) => (
              <Link key={label} href={to} prefetch={false} title={label} aria-current={on ? 'page' : undefined} className="sidebar-link" aria-label={pilot ? label : undefined} onClick={() => setMobileOpen(false)}>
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
    <div className={`workspace-frame ${pilot ? `workbench workbench--${pilot}` : ''}`} data-collapsed={collapsed}>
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
              <Dialog.Content className={pilot ? "mobile-sidebar workbench-drawer" : "mobile-sidebar"}>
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
                <Link href="/" className="hidden text-muted sm:inline">Repositories</Link>
                <ChevronRight size={14} className="hidden text-muted sm:inline" aria-hidden />
                <Link href={`/${encodeURIComponent(repository.key)}`} className="truncate font-medium text-fg">{repository.name}</Link>
                {current && <><ChevronRight size={14} className="text-muted" aria-hidden /><span className="truncate text-muted">{current.label}</span></>}
              </>
            ) : <span>{pathname === '/connect' ? 'Connect AI' : 'Repositories'}</span>}
          </div>
          <QuickSearch workbench={!!pilot} repository={repository?.searchable ? repository : undefined} commands={[...workspace, ...(groups?.flatMap((group) => group.items) ?? [])]} />
          <ThemeToggle />
        </header>
        <main id="workspace-main" className="workspace-main">{children}</main>
      </div>
    </div>
  )
}

export interface NavItem {
  to: string
  label: string
  icon: typeof BookMarked
  on: boolean
}

/** Rust remains responsible for authentication. The API client handles login redirects on 401. */
export function AppShell({ children }: { children: ReactNode }) {
  const self = useSelf()
  const pathname = usePathname()
  const pilot = pathname === '/' ? 'catalog' : undefined
  if (self.isPending) return <WorkspaceFrame pilot={pilot}><Skeleton /></WorkspaceFrame>
  if (self.isError) return <WorkspaceFrame pilot={pilot}><ErrorBox error={self.error} /></WorkspaceFrame>
  return children
}
