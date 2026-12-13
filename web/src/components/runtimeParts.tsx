'use client'

import { useEffect, useRef } from 'react'
import type { ReactNode } from 'react'
import Link from 'next/link'
import { ChevronRight } from 'lucide-react'
import { ApiError } from '../lib/api'
import type { Execution, ExecutionStatus, Runner, Workspace, WorkspaceStatus } from '../lib/api'
import { StatusDot } from './ui'
import type { Tone } from './ui'

export const workspaceUrl = (repo: string, id: string) => `/${encodeURIComponent(repo)}/workspaces/${encodeURIComponent(id)}`
export const executionUrl = (repo: string, id: string) => `/${encodeURIComponent(repo)}/executions/${encodeURIComponent(id)}`

const workspaceTones: Record<WorkspaceStatus, [Tone, string]> = {
  creating: ['warn', 'Creating'],
  ready: ['good', 'Ready'],
  failed: ['bad', 'Failed'],
  destroying: ['warn', 'Removing'],
  destroyed: ['idle', 'Removed'],
  expired: ['idle', 'Expired'],
}

const executionTones: Record<ExecutionStatus, [Tone, string]> = {
  running: ['good', 'Running'],
  completed: ['idle', 'Completed'],
  failed: ['bad', 'Failed'],
  timed_out: ['bad', 'Timed out'],
  cancelled: ['idle', 'Cancelled'],
  lost: ['warn', 'Lost'],
}

export const runnerTones: Record<Runner['status'], [Tone, string]> = {
  online: ['good', 'Online'],
  paused: ['warn', 'Paused'],
  offline: ['idle', 'Offline'],
  unsupported: ['bad', 'Update required'],
}

export function WorkspaceState({ workspace }: { workspace: Pick<Workspace, 'status'> }) {
  const [tone, label] = workspaceTones[workspace.status] ?? ['idle', workspace.status]
  return <StatusDot tone={tone}>{label}</StatusDot>
}

export function ExecutionState({ execution }: { execution: Pick<Execution, 'status' | 'exitCode' | 'cancelRequested'> }) {
  const [tone, label] = executionTones[execution.status] ?? ['idle', execution.status]
  const exit = execution.status === 'completed' && execution.exitCode !== null && execution.exitCode !== 0
  return (
    <StatusDot tone={exit ? 'bad' : tone}>
      {exit ? `Exit ${execution.exitCode}` : label}
      {execution.status === 'running' && execution.cancelRequested && ' · cancelling'}
    </StatusDot>
  )
}

export function duration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return '—'
  if (ms < 1000) return `${ms} ms`
  const seconds = ms / 1000
  if (seconds < 60) return `${seconds.toFixed(seconds < 10 ? 1 : 0)} s`
  const minutes = Math.floor(seconds / 60)
  return `${minutes} min ${Math.round(seconds % 60)} s`
}

export function bytes(size: number | null | undefined): string {
  if (size === null || size === undefined) return '—'
  if (size < 1024) return `${size} B`
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`
  return `${(size / 1024 / 1024).toFixed(1)} MB`
}

/** The runtime endpoints exist only when the server runs with runners enabled; otherwise they answer 404. */
export function runtimeUnavailable(error: unknown): boolean {
  return error instanceof ApiError && (error.status === 404 || error.code === 'runners_disabled')
}

export function RuntimeOff() {
  return (
    <p className="empty-note">
      <strong>Runners are not enabled on this server</strong>
      Devices, workspaces and executions appear here once the server runs with <code className="mono">runners.enabled</code>.
    </p>
  )
}

export function RepoLink({ repo }: { repo: string }) {
  return <Link className="mono" href={`/${encodeURIComponent(repo)}`}>{repo}</Link>
}

/**
 * A secondary section: open on wide screens, closed on phones until tapped. The summary is the
 * panel header, so the section stays reachable by keyboard and screen readers either way.
 */
export function Collapsible({ title, meta, children, defaultOpenOnMobile = false, className = '' }: {
  title: ReactNode
  meta?: ReactNode
  children: ReactNode
  defaultOpenOnMobile?: boolean
  className?: string
}) {
  // Uncontrolled: the server renders it open; on phones it closes once after mounting.
  const ref = useRef<HTMLDetailsElement>(null)
  useEffect(() => {
    if (!defaultOpenOnMobile && ref.current && window.matchMedia('(max-width: 767px)').matches) ref.current.open = false
  }, [defaultOpenOnMobile])
  return (
    <details ref={ref} className={`panel collapsible ${className}`} open>
      <summary className="panel-header">
        <span className="panel-title"><ChevronRight size={14} className="collapsible-chevron" aria-hidden />{title}</span>
      </summary>
      {/* Outside the summary: a button or select there would also open and close the section. */}
      {meta && <span className="collapsible-meta section-note">{meta}</span>}
      {children}
    </details>
  )
}
