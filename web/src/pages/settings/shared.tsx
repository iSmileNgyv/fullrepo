import type { ReactNode } from 'react'
import { ApiError } from '../../lib/api'
import { ErrorBox } from '../../components/ui'

export function Field({
  label,
  hint,
  children,
}: {
  label: string
  hint?: ReactNode
  children: ReactNode
}) {
  return (
    <label className="block">
      <span className="mb-1 block text-sm font-medium">{label}</span>
      {children}
      {hint && <span className="mt-1 block text-xs text-muted">{hint}</span>}
    </label>
  )
}

export function Check({
  checked,
  onChange,
  children,
  disabled,
}: {
  checked: boolean
  onChange: (v: boolean) => void
  children: ReactNode
  disabled?: boolean
}) {
  return (
    <label className="flex items-center gap-2 text-sm">
      <input
        type="checkbox"
        checked={checked}
        disabled={disabled}
        onChange={(e) => onChange(e.target.checked)}
      />
      {children}
    </label>
  )
}

export function PageTitle({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="mb-3">
      <h1 className="text-lg font-semibold">{title}</h1>
      {children && <p className="text-sm text-muted">{children}</p>}
    </div>
  )
}

export function MutationError({ error }: { error: unknown }) {
  if (!error) return null
  return <ErrorBox error={error instanceof ApiError || error instanceof Error ? error : new Error(String(error))} />
}
