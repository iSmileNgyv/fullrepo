'use client'

import { useState } from 'react'
import type { ReactNode } from 'react'
import Link from 'next/link'
import { toast } from 'sonner'
import { AlertCircle, Check, Copy, Loader2 } from 'lucide-react'
import { ApiError, ruleViolations } from '../lib/api'
import { shortId } from '../lib/format'
import { RuleDetailList, ruleLabels } from './ruleParts'

export const btn =
  'inline-flex min-h-[34px] items-center gap-1.5 rounded-lg border border-line bg-surface px-3 text-[13px] font-medium text-fg hover:bg-inset disabled:opacity-50 whitespace-nowrap'
export const btnPrimary =
  'inline-flex min-h-[34px] items-center gap-1.5 rounded-lg border border-primary bg-primary px-3 text-[13px] font-medium text-primary-fg hover:opacity-90 disabled:opacity-50 whitespace-nowrap'
export const input =
  'w-full min-h-[34px] rounded-lg border border-line bg-surface px-3 py-1.5 text-[13px] text-fg placeholder:text-muted focus:border-[var(--line-strong)] focus:ring-[3px] focus:ring-inset'

export function Skeleton({ label = 'Loading' }: { label?: string }) {
  return (
    <div className="panel p-4" role="status" aria-label={label}>
      <div className="mb-4 h-5 w-36 rounded bg-inset motion-safe:animate-pulse" />
      {[0, 1, 2, 3].map((row) => <div key={row} className="mb-2 h-8 rounded bg-subtle motion-safe:animate-pulse" />)}
    </div>
  )
}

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
      className="my-3 flex items-start gap-2 rounded-md border border-bad bg-bad-soft p-3 text-sm text-fg"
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
  return <div className="empty-note">{children}</div>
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
    <section className={`panel ${className}`}>
      {(title || right) && (
        <header className="panel-header flex-wrap py-1.5">
          <div className="panel-title min-w-0">{title}</div>
          <div className="flex min-w-0 flex-wrap items-center gap-2">{right}</div>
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
  const tones = { neutral: '', good: ' chip--good', bad: ' chip--bad', accent: ' chip--accent', warn: ' chip--warn' }
  return <span className={`chip${tones[tone]}`}>{children}</span>
}

export function CopyButton({ text, label = 'Copy' }: { text: string; label?: string }) {
  const [done, setDone] = useState(false)
  return (
    <button
      type="button"
      className="inline-grid min-h-7 min-w-7 place-items-center rounded p-1.5 text-muted hover:bg-inset hover:text-fg"
      title={label}
      aria-label={label}
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(text)
          setDone(true)
          toast.success('Copied to clipboard')
          setTimeout(() => setDone(false), 1500)
        } catch {
          toast.error('Clipboard access is unavailable')
        }
      }}
    >
      {done ? <Check className="h-3.5 w-3.5 text-good" /> : <Copy className="h-3.5 w-3.5" />}
    </button>
  )
}

export function CommitLink({ repo, id }: { repo: string; id: string }) {
  return (
    <Link
      href={`/${encodeURIComponent(repo)}/commit/${encodeURIComponent(id)}`}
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

/** Page title, one-line purpose and the page's own actions, as on every FullRepo screen. */
export function PageHeader({ title, subtitle, eyebrow, actions }: {
  title: ReactNode
  subtitle?: ReactNode
  eyebrow?: ReactNode
  actions?: ReactNode
}) {
  return (
    <header className="page-header">
      <div>
        {eyebrow && <div className="page-eyebrow">{eyebrow}</div>}
        <h1 className="page-title">{title}</h1>
        {subtitle && <p className="page-subtitle">{subtitle}</p>}
      </div>
      {actions && <div className="page-actions">{actions}</div>}
    </header>
  )
}

/** One figure in a stat strip. Values always come from an API answer; pass `undefined` while loading. */
export function Stat({ label, value, meta, icon: Icon, href }: {
  label: string
  value: ReactNode | undefined
  meta?: ReactNode
  icon?: typeof Check
  href?: string
}) {
  const body = (
    <>
      <span className="stat-label">{Icon && <Icon size={13} aria-hidden />}{label}</span>
      <span className="stat-value">{value ?? <span className="inline-block h-5 w-10 rounded bg-inset align-middle motion-safe:animate-pulse" aria-label="Loading" />}</span>
      {meta && <span className="stat-meta">{meta}</span>}
    </>
  )
  return href ? <Link className="stat" href={href}>{body}</Link> : <div className="stat">{body}</div>
}

export type Tone = 'good' | 'bad' | 'warn' | 'idle'

export function StatusDot({ tone, children }: { tone: Tone; children: ReactNode }) {
  return <span className="status"><span className={`dot dot--${tone}`} aria-hidden />{children}</span>
}
