'use client'

import { useState } from 'react'
import type { ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ChevronLeft, File as FileIcon, Folder, FolderOpen } from 'lucide-react'
import { api, ApiError } from '../../lib/api'
import { btn, Empty, ErrorBox, Spinner } from '../../components/ui'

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
      <h1 className="page-title">{title}</h1>
      {children && <p className="text-sm text-muted">{children}</p>}
    </div>
  )
}

export function MutationError({ error }: { error: unknown }) {
  if (!error) return null
  return <ErrorBox error={error instanceof ApiError || error instanceof Error ? error : new Error(String(error))} />
}

/** Lets the user pick a file or folder from the repository tree. */
export function PathPicker({ repo, branch, onPick }: { repo: string; branch: string; onPick: (path: string) => void }) {
  const [dir, setDir] = useState('')
  const q = useQuery({ queryKey: ['tree', repo, branch, dir], queryFn: () => api.tree(repo, branch, dir) })
  const parent = dir.includes('/') ? dir.slice(0, dir.lastIndexOf('/')) : ''
  return (
    <div className="rounded-md border border-line">
      <div className="flex items-center gap-2 border-b border-line bg-subtle px-2 py-1 text-xs">
        {dir && (
          <button type="button" className="rounded p-0.5 hover:bg-inset" aria-label="Up one level" onClick={() => setDir(parent)}>
            <ChevronLeft className="h-4 w-4" />
          </button>
        )}
        <FolderOpen className="h-3.5 w-3.5 text-muted" aria-hidden />
        <span className="font-mono">/{dir}</span>
        <span className="flex-1" />
        <button type="button" className={btn} onClick={() => onPick(dir ? `${dir}/` : '/')}>
          Use this folder
        </button>
      </div>
      <div className="max-h-56 overflow-auto">
        {q.isPending ? (
          <Spinner />
        ) : q.isError ? (
          <ErrorBox error={q.error} />
        ) : q.data.entries.length === 0 ? (
          <Empty>Empty folder.</Empty>
        ) : (
          <ul>
            {q.data.entries.map((e) => (
              <li key={e.path} className="flex items-center gap-2 border-b border-line px-2 py-1 text-sm last:border-b-0">
                {e.type === 'DIR' ? (
                  <button type="button" className="flex flex-1 items-center gap-2 text-left" onClick={() => setDir(e.path)}>
                    <Folder className="h-4 w-4 text-accent" aria-hidden />
                    {e.name}
                  </button>
                ) : (
                  <span className="flex flex-1 items-center gap-2">
                    <FileIcon className="h-4 w-4 text-muted" aria-hidden />
                    {e.name}
                  </span>
                )}
                <button type="button" className="text-xs text-accent hover:underline" onClick={() => onPick(e.type === 'DIR' ? `${e.path}/` : e.path)}>
                  Select
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  )
}
