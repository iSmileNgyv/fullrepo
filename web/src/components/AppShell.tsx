import { Link, Outlet } from 'react-router-dom'
import { LogOut, Plug, Monitor, Moon, Sun } from 'lucide-react'
import { logoutUrl } from '../lib/api'
import { useSelf } from '../lib/queries'
import { useTheme } from '../lib/theme'
import logo from '../assets/logo.png'
import { Avatar, ErrorBox, Spinner } from './ui'

function ThemeToggle() {
  const { choice, cycle } = useTheme()
  const Icon = choice === 'light' ? Sun : choice === 'dark' ? Moon : Monitor
  return (
    <button
      type="button"
      onClick={cycle}
      className="rounded p-1.5 text-white/80 hover:bg-white/10 hover:text-white"
      title={`Theme: ${choice} (click to change)`}
      aria-label={`Theme: ${choice}. Click to change.`}
    >
      <Icon className="h-4 w-4" />
    </button>
  )
}

export function TopBar() {
  const self = useSelf()
  const name = self.data?.displayName || self.data?.email
  return (
    <header className="bg-[var(--header)] text-white">
      <div className="mx-auto flex h-12 max-w-[1280px] items-center gap-3 px-4">
        <Link to="/" className="flex items-center gap-2 font-semibold text-white hover:no-underline">
          <img src={logo} alt="FullRepo" title="FullRepo" className="h-8 w-8 rounded-md" />
        </Link>
        <div className="flex-1" />
        <Link
          to="/connect"
          className="inline-flex items-center gap-1.5 rounded p-1.5 text-sm text-white/80 hover:bg-white/10 hover:text-white hover:no-underline"
          title="Connect AI"
          aria-label="Connect AI"
        >
          <Plug className="h-4 w-4" />
          <span className="hidden sm:inline">Connect AI</span>
        </Link>
        <ThemeToggle />
        {name && (
          <div className="flex items-center gap-2">
            <Avatar name={name} />
            <span className="hidden max-w-[200px] truncate text-sm sm:inline">{name}</span>
          </div>
        )}
        <a
          href={logoutUrl()}
          className="rounded p-1.5 text-white/80 hover:bg-white/10 hover:text-white hover:no-underline"
          title="Sign out"
          aria-label="Sign out"
        >
          <LogOut className="h-4 w-4" />
        </a>
      </div>
    </header>
  )
}

/** Authenticated frame: loads the current user, 401 is redirected to /login by the API client. */
export function AppShell() {
  const self = useSelf()
  return (
    <div className="min-h-screen bg-canvas">
      <TopBar />
      {self.isPending ? (
        <Spinner />
      ) : self.isError ? (
        <ErrorBox error={self.error} />
      ) : (
        <Outlet />
      )}
    </div>
  )
}
