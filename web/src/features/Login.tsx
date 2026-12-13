'use client'

import { useQueryParams } from '../lib/queryParams'
import { LogIn } from 'lucide-react'
import { startLogin } from '../lib/api'
import { btnPrimary } from '../components/ui'
import { Brand, ThemeToggle } from '../components/AppShell'

/** Only same-origin absolute paths are allowed as a return target. */
function safeReturn(value: string | null): string {
  if (value && value.startsWith('/') && !value.startsWith('//') && !value.startsWith('/\\')) {
    return value
  }
  return '/'
}

export default function Login() {
  const [params] = useQueryParams()
  const returnTo = safeReturn(params.get('return'))
  return (
    <main className="grid min-h-dvh place-items-center bg-subtle px-4 py-12">
      <div className="absolute right-4 top-4"><ThemeToggle /></div>
      <section className="w-full max-w-[420px] rounded-xl border border-line bg-canvas p-7 sm:p-9">
        <Brand />
        <h1 className="page-title mb-2 mt-8">Sign in to FullRepo</h1>
        <p className="mb-6 max-w-[30ch] text-muted">Use your ISO account to access your repositories and code reviews.</p>
        <button type="button" className={`${btnPrimary} w-full justify-center py-2.5`} onClick={() => startLogin(returnTo)}>
          <LogIn className="h-4 w-4" aria-hidden /> Sign in with ISO
        </button>
      </section>
    </main>
  )
}
