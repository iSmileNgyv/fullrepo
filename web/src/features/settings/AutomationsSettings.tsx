'use client'

import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import Link from 'next/link'
import { automationEvents, automationKinds, RunStatusBadge } from '../../components/automationParts'
import { useRepoCtx } from '../../components/RepoLayout'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../../components/ui'
import { api, ApiError } from '../../lib/api'
import type { Automation, AutomationEvent, AutomationInput, AutomationTemplate } from '../../lib/api'
import { cronPresets, describeCron, nextRuns, timezones } from '../../lib/cron'
import { fullDate } from '../../lib/format'
import { usePermissions } from '../../lib/queries'
import { repoPath } from '../../lib/refs'
import { Check, Field, PageTitle } from './shared'

const fieldLabels: Record<string, string> = {
  name: 'Name',
  schedule: 'Schedule',
  timezone: 'Timezone',
  events: 'Events',
  branchFilter: 'Branch filter',
  pathFilter: 'Path filter',
  instructions: 'Instructions',
}
const eventKeys = Object.keys(automationEvents) as AutomationEvent[]
const CUSTOM = '__custom'

function SaveError({ error }: { error: unknown }) {
  if (!error) return null
  if (error instanceof ApiError) {
    if (error.status === 403) {
      return (
        <p className="wrap-anywhere rounded-md border border-bad bg-bad-soft p-3 text-sm" role="alert">
          You are not allowed to change automations. This needs repository admin rights and a human sign-in; AI tokens cannot create or edit automations.
        </p>
      )
    }
    const field = (error.body as { field?: unknown } | null)?.field
    if (error.status === 400 && typeof field === 'string' && field) {
      return (
        <p className="wrap-anywhere rounded-md border border-bad bg-bad-soft p-3 text-sm" role="alert">
          <strong>{fieldLabels[field] ?? field}</strong> · {error.message}
        </p>
      )
    }
  }
  return <ErrorBox error={error} />
}

function blank(t: AutomationTemplate): AutomationInput {
  return {
    name: t.name,
    kind: t.kind,
    triggerType: t.triggerType,
    schedule: t.schedule,
    timezone: t.timezone ?? 'UTC',
    events: t.events ?? [],
    branchFilter: null,
    pathFilter: null,
    instructions: t.instructions,
    enabled: true,
  }
}

function AutomationForm({ repo, automation, initial, onDone }: {
  repo: string
  automation?: Automation
  initial: AutomationInput
  onDone: () => void
}) {
  const qc = useQueryClient()
  const [form, setForm] = useState<AutomationInput>(initial)
  const set = <K extends keyof AutomationInput>(k: K, v: AutomationInput[K]) => setForm((f) => ({ ...f, [k]: v }))
  const isSchedule = form.triggerType === 'schedule'
  const preset = cronPresets.some((p) => p.cron === form.schedule) ? form.schedule! : CUSTOM
  const zones = timezones()
  const preview = isSchedule && form.schedule ? nextRuns(form.schedule, form.timezone) : null
  const save = useMutation({
    mutationFn: () => {
      const body: AutomationInput = {
        ...form,
        schedule: isSchedule ? (form.schedule?.trim() || null) : null,
        events: isSchedule ? [] : form.events,
        branchFilter: form.branchFilter?.trim() || null,
        pathFilter: form.pathFilter?.trim() || null,
      }
      return automation ? api.updateAutomation(repo, automation.id, body) : api.createAutomation(repo, body)
    },
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['automations', repo] })
      onDone()
    },
  })

  return (
    <form className="space-y-3 p-3" onSubmit={(e) => { e.preventDefault(); if (!save.isPending) save.mutate() }}>
      <fieldset disabled={save.isPending} className="space-y-3">
        <p className="text-sm text-muted">Kind: {automationKinds[form.kind]} · Trigger: {isSchedule ? 'Schedule' : 'Event'}</p>
        <Field label={fieldLabels.name}>
          <input className={input} value={form.name} maxLength={200} required onChange={(e) => set('name', e.target.value)} />
        </Field>
        {isSchedule ? (
          <>
            <div className="grid gap-3 sm:grid-cols-2">
              <Field label={fieldLabels.schedule}>
                <select className={input} value={preset} onChange={(e) => e.target.value !== CUSTOM && set('schedule', e.target.value)}>
                  {cronPresets.map((p) => <option key={p.cron} value={p.cron}>{p.label}</option>)}
                  <option value={CUSTOM}>Custom cron…</option>
                </select>
              </Field>
              <Field label="Cron expression" hint="Five fields: minute hour day month weekday. Minimum interval is 15 minutes.">
                <input className={input + ' font-mono'} value={form.schedule ?? ''} required onChange={(e) => set('schedule', e.target.value)} placeholder="0 8 * * *" />
              </Field>
            </div>
            <Field label={fieldLabels.timezone}>
              <input className={input} list="automation-timezones" value={form.timezone} onChange={(e) => set('timezone', e.target.value)} required />
              <datalist id="automation-timezones">{zones.map((z) => <option key={z} value={z} />)}</datalist>
            </Field>
            <div className="text-sm">
              <span className="font-medium">{describeCron(form.schedule)}</span> ({form.timezone})
              {preview ? (
                <ul className="mt-1 list-disc pl-5 text-xs text-muted">
                  {preview.map((d) => <li key={d.toISOString()}>{fullDate(d.toISOString())}</li>)}
                </ul>
              ) : (
                <p className="mt-1 text-xs text-muted">
                  {automation?.nextRunAt
                    ? <>Next run (server): {fullDate(automation.nextRunAt)}. It is recalculated after saving.</>
                    : 'The next run time is calculated by the server after saving.'}
                </p>
              )}
            </div>
          </>
        ) : (
          <fieldset>
            <legend className="mb-1 text-sm font-medium">{fieldLabels.events}</legend>
            <div className="flex flex-wrap gap-x-4 gap-y-2">
              {eventKeys.map((ev) => (
                <Check key={ev} checked={form.events.includes(ev)} onChange={(on) => set('events', on ? [...form.events, ev] : form.events.filter((x) => x !== ev))}>
                  {automationEvents[ev]} <code className="text-xs text-muted">{ev}</code>
                </Check>
              ))}
            </div>
          </fieldset>
        )}
        <div className="grid gap-3 sm:grid-cols-2">
          <Field label={fieldLabels.branchFilter} hint="Glob, for example main or release/*. Blank matches all branches.">
            <input className={input + ' font-mono'} value={form.branchFilter ?? ''} onChange={(e) => set('branchFilter', e.target.value)} />
          </Field>
          <Field label={fieldLabels.pathFilter} hint="Glob. Event runs start only when a changed path matches.">
            <input className={input + ' font-mono'} value={form.pathFilter ?? ''} onChange={(e) => set('pathFilter', e.target.value)} />
          </Field>
        </div>
        <Field label={fieldLabels.instructions} hint="Markdown, 1 to 20000 characters. The agent receives this together with the run context.">
          <textarea className={input + ' font-mono'} rows={10} value={form.instructions} maxLength={20000} required onChange={(e) => set('instructions', e.target.value)} />
        </Field>
        <Check checked={form.enabled} onChange={(v) => set('enabled', v)}>Enabled</Check>
      </fieldset>
      <SaveError error={save.error} />
      <div className="flex gap-2">
        <button type="submit" className={btnPrimary} disabled={save.isPending}>{save.isPending ? 'Saving…' : automation ? 'Save automation' : 'Create automation'}</button>
        <button type="button" className={btn} onClick={onDone}>Cancel</button>
      </div>
    </form>
  )
}

function toInput(a: Automation): AutomationInput {
  return {
    name: a.name, kind: a.kind, triggerType: a.triggerType, schedule: a.schedule, timezone: a.timezone,
    events: a.events, branchFilter: a.branchFilter, pathFilter: a.pathFilter, instructions: a.instructions, enabled: a.enabled,
  }
}

function AutomationRow({ repo, automation }: { repo: string; automation: Automation }) {
  const qc = useQueryClient()
  const [editing, setEditing] = useState(false)
  const refresh = () => {
    void qc.invalidateQueries({ queryKey: ['automations', repo] })
    void qc.invalidateQueries({ queryKey: ['automation-runs', repo] })
  }
  const toggle = useMutation({
    mutationFn: (enabled: boolean) => api.updateAutomation(repo, automation.id, { enabled }),
    onSuccess: refresh,
  })
  const run = useMutation({ mutationFn: () => api.runAutomation(repo, automation.id), onSuccess: refresh })
  const a = automation
  return (
    <Box
      title={<span className="wrap-anywhere">{a.name}</span>}
      right={
        <>
          <button type="button" className={btn} disabled={run.isPending} onClick={() => run.mutate()}>{run.isPending ? 'Starting…' : 'Run now'}</button>
          <button type="button" className={btn} onClick={() => setEditing(!editing)}>{editing ? 'Close' : 'Edit'}</button>
        </>
      }
    >
      <div className="space-y-2 p-3 text-sm">
        <div className="flex flex-wrap items-center gap-2">
          <Badge>{automationKinds[a.kind]}</Badge>
          <Badge tone="accent">{a.triggerType === 'schedule' ? 'Schedule' : 'Event'}</Badge>
          {a.lastRunStatus && <RunStatusBadge status={a.lastRunStatus} />}
          <span className="flex-1" />
          <Check checked={a.enabled} disabled={toggle.isPending} onChange={(v) => toggle.mutate(v)}>Enabled</Check>
        </div>
        <dl className="grid gap-x-6 gap-y-1 text-xs text-muted sm:grid-cols-2">
          {a.triggerType === 'schedule' ? (
            <>
              <div><dt className="inline">Schedule: </dt><dd className="inline text-fg">{describeCron(a.schedule)} ({a.timezone})</dd></div>
              <div><dt className="inline">Next run: </dt><dd className="inline text-fg">{a.enabled && a.nextRunAt ? fullDate(a.nextRunAt) : '—'}</dd></div>
            </>
          ) : (
            <div><dt className="inline">Events: </dt><dd className="inline text-fg">{a.events.map((e) => automationEvents[e] ?? e).join(', ') || '—'}</dd></div>
          )}
          <div><dt className="inline">Last run: </dt><dd className="inline text-fg">{a.lastRunAt ? fullDate(a.lastRunAt) : 'Never'}</dd></div>
          <div><dt className="inline">Skipped runs: </dt><dd className="inline text-fg" title="Runs not created because the previous run was still open">{a.skippedRuns ?? 0}</dd></div>
        </dl>
        {toggle.isError && <SaveError error={toggle.error} />}
        {run.isError && <SaveError error={run.error} />}
        {run.isSuccess && <p className="text-xs text-muted">Run queued. It will appear in <Link href={`${repoPath(repo)}/automations`}>run history</Link>.</p>}
      </div>
      {editing && <div className="border-t border-line"><AutomationForm repo={repo} automation={a} initial={toInput(a)} onDone={() => setEditing(false)} /></div>}
    </Box>
  )
}

export default function AutomationsSettings() {
  const { key } = useRepoCtx()
  const permissions = usePermissions(key)
  const canManage = permissions.data?.permissions.canManageRepo === true
  const list = useQuery({ queryKey: ['automations', key], queryFn: () => api.automations(key), enabled: canManage })
  const templates = useQuery({ queryKey: ['automation-templates', key], queryFn: () => api.automationTemplates(key), enabled: canManage })
  const [creating, setCreating] = useState<AutomationTemplate | null>(null)

  if (permissions.isPending) return <Spinner />
  if (permissions.isError) return <ErrorBox error={permissions.error} />
  if (!canManage) return <Box><Empty>You need the manage permission to change automations.</Empty></Box>

  return (
    <div className="space-y-3">
      <PageTitle title="Automations">
        Scheduled and event-driven jobs for external agents. Results appear under the <Link href={`${repoPath(key)}/automations`}>Automations</Link> tab.
      </PageTitle>
      {creating ? (
        <Box title="New automation">
          <AutomationForm key={creating.kind} repo={key} initial={blank(creating)} onDone={() => setCreating(null)} />
        </Box>
      ) : (
        <Box title="New automation">
          <div className="p-3">
            {templates.isPending ? <Spinner /> : templates.isError ? <ErrorBox error={templates.error} /> : (
              <div className="flex flex-wrap gap-2">
                {templates.data.map((t) => (
                  <button key={t.kind} type="button" className={btn} onClick={() => setCreating(t)} title={describeCron(t.schedule)}>
                    {t.name}
                  </button>
                ))}
              </div>
            )}
          </div>
        </Box>
      )}
      {list.isPending ? <Spinner /> : list.isError ? <ErrorBox error={list.error} /> : list.data.length === 0 ? (
        <Box><Empty>No automations yet. Pick a template above.</Empty></Box>
      ) : (
        list.data.map((a) => <AutomationRow key={a.id + ':' + a.updatedAt} repo={key} automation={a} />)
      )}
    </div>
  )
}
