import { useState } from 'react'
import type { ReactNode } from 'react'
import { Link } from 'react-router-dom'
import { AlertCircle, Check, Copy, Loader2 } from 'lucide-react'
import { ApiError, ruleViolations } from '../lib/api'
import { shortId } from '../lib/format'
import { RuleDetailList, ruleLabels } from './ruleParts'

export const btn =
  'inline-flex items-center gap-1.5 rounded-md border border-line bg-subtle px-3 py-1 text-sm font-medium text-fg hover:bg-inset disabled:opacity-50 whitespace-nowrap'
export const btnPrimary =
  'inline-flex items-center gap-1.5 rounded-md border border-transparent bg-good px-3 py-1 text-sm font-medium text-white hover:opacity-90 disabled:opacity-50 whitespace-nowrap'
export const input =
  'w-full rounded-md border border-line bg-canvas px-3 py-1.5 text-sm text-fg placeholder:text-muted focus:border-accent focus:outline-none'

export function Spinner({ label = 'Loading' }: { label?: string }) {
  return (
    <div className="flex items-center gap-2 p-6 text-muted" role="status">
      <Loader2 className="h-4 w-4 animate-spin" aria-hidden />
      <span>{label}…</span>
    </div>
  )
}

export function ErrorBox({ error, repo }: { error: unknown; repo?: string }) {
  const e = error as Error
  const code = error instanceof ApiError ? error.code : null
  const violations = ruleViolations(error)
  return (
    <div
      className="m-4 flex items-start gap-2 rounded-md border border-bad bg-bad-soft p-3 text-sm text-fg"
      role="alert"
    >
      <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-bad" aria-hidden />
      <div className="min-w-0 wrap-anywhere">
        {violations.length > 0 ? (
          <>
            <p className="font-medium">Repository rules blocked this action</p>
            <ul className="mt-1 list-disc space-y-2 pl-5">
              {violations.map((violation) => (
                <li key={violation.rule}>
                  <span className="font-medium">{ruleLabels[violation.rule] ?? violation.rule}</span>
                  <p>{violation.message}</p>
                  <RuleDetailList details={violation} repo={repo} />
                </li>
              ))}
            </ul>
          </>
        ) : (
          <>
            <div className="font-medium">{e?.message ?? 'Something went wrong'}</div>
            {code && <div className="text-xs text-muted">{code}</div>}
          </>
        )}
      </div>
    </div>
  )
}

export function Empty({ children }: { children: ReactNode }) {
  return <div className="p-8 text-center text-muted">{children}</div>
}

export function Box({
  title,
  right,
  children,
  className = '',
}: {
  title?: ReactNode
  right?: ReactNode
  children: ReactNode
  className?: string
}) {
  return (
    <section className={`overflow-hidden rounded-md border border-line bg-canvas ${className}`}>
      {(title || right) && (
        <header className="flex items-center justify-between gap-2 border-b border-line bg-subtle px-3 py-2 text-sm">
          <div className="min-w-0 font-semibold">{title}</div>
          <div className="flex shrink-0 items-center gap-2">{right}</div>
        </header>
      )}
      {children}
    </section>
  )
}

export function Badge({
  children,
  tone = 'neutral',
}: {
  children: ReactNode
  tone?: 'neutral' | 'good' | 'bad' | 'accent' | 'warn'
}) {
  const tones = {
    neutral: 'border-line text-muted',
    good: 'border-good text-good',
    bad: 'border-bad text-bad',
    accent: 'border-accent text-accent',
    warn: 'border-warn text-warn',
  }
  return (
    <span className={`inline-flex items-center rounded-full border px-2 text-xs ${tones[tone]}`}>
      {children}
    </span>
  )
}

export function CopyButton({ text, label = 'Copy' }: { text: string; label?: string }) {
  const [done, setDone] = useState(false)
  return (
    <button
      type="button"
      className="rounded p-1 text-muted hover:bg-inset hover:text-fg"
      title={label}
      aria-label={label}
      onClick={() => {
        void navigator.clipboard?.writeText(text).then(() => {
          setDone(true)
          setTimeout(() => setDone(false), 1500)
        })
      }}
    >
      {done ? <Check className="h-3.5 w-3.5 text-good" /> : <Copy className="h-3.5 w-3.5" />}
    </button>
  )
}

export function CommitLink({ repo, id }: { repo: string; id: string }) {
  return (
    <Link
      to={`/${encodeURIComponent(repo)}/commit/${encodeURIComponent(id)}`}
      className="font-mono text-xs"
    >
      {shortId(id)}
    </Link>
  )
}

export function Avatar({ name }: { name: string }) {
  const letter = (name.trim()[0] ?? '?').toUpperCase()
  return (
    <span
      className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-accent-soft text-[11px] font-semibold text-accent"
      aria-hidden
    >
      {letter}
    </span>
  )
}
