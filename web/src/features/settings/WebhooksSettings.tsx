'use client'

import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ChevronDown, ChevronRight, Pencil, Plus, RotateCw, Send, Trash2 } from 'lucide-react'
import { api } from '../../lib/api'
import type { Webhook, WebhookDelivery, WebhookEvent, WebhookInput } from '../../lib/api'
import { fullDate, timeAgo } from '../../lib/format'
import { useRepoCtx } from '../../components/RepoLayout'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../../components/ui'
import { Check, Field, MutationError, PageTitle } from './shared'

const EVENT_GROUPS: { title: string; events: WebhookEvent[] }[] = [
  { title: 'Commits', events: ['push'] },
  { title: 'Files', events: ['file.added', 'file.modified', 'file.deleted', 'file.moved'] },
  { title: 'Branches and tags', events: ['branch.created', 'branch.deleted', 'tag.created', 'release.created'] },
  { title: 'Automations', events: ['automation.run.pending', 'automation.run.finished'] },
  { title: 'Pull requests', events: ['pull_request.opened', 'pull_request.merged', 'pull_request.closed'] },
]

function statusTone(status: WebhookDelivery['status']) {
  return status === 'ok' ? 'good' : status === 'failed' ? 'bad' : 'warn'
}

function WebhookForm({
  repo,
  hook,
  onDone,
}: {
  repo: string
  hook: Webhook | null
  onDone: () => void
}) {
  const qc = useQueryClient()
  const [url, setUrl] = useState(hook?.url ?? '')
  const [secret, setSecret] = useState('')
  const [clearSecret, setClearSecret] = useState(false)
  const [events, setEvents] = useState<WebhookEvent[]>(hook?.events ?? ['push'])
  const [pathFilter, setPathFilter] = useState(hook?.pathFilter ?? '')
  const [branchFilter, setBranchFilter] = useState(hook?.branchFilter ?? '')
  const [enabled, setEnabled] = useState(hook?.enabled ?? true)

  const save = useMutation({
    mutationFn: () => {
      const body: WebhookInput = { url: url.trim(), events, pathFilter: pathFilter.trim(), branchFilter: branchFilter.trim(), enabled }
      if (secret) body.secret = secret
      else if (clearSecret) body.secret = ''
      return hook ? api.updateWebhook(repo, hook.id, body) : api.createWebhook(repo, body)
    },
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['webhooks', repo] })
      onDone()
    },
  })
  const toggle = (event: WebhookEvent, on: boolean) =>
    setEvents(on ? [...events, event] : events.filter((e) => e !== event))

  return (
    <Box title={hook ? 'Edit webhook' : 'New webhook'}>
      <form
        className="space-y-4 p-4"
        onSubmit={(e) => {
          e.preventDefault()
          save.mutate()
        }}
      >
        <Field label="Payload URL" hint="Receives a JSON POST for each event.">
          <input
            className={input}
            type="url"
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="https://example.com/hooks/fullrepo"
            required
          />
        </Field>
        <Field
          label="Secret"
          hint={
            hook?.hasSecret
              ? 'A secret is set. Leave empty to keep it. It signs each request in X-FullRepo-Signature (sha256=HMAC).'
              : 'Optional. Signs each request in X-FullRepo-Signature (sha256=HMAC of the body).'
          }
        >
          <input
            className={input}
            type="password"
            autoComplete="new-password"
            value={secret}
            onChange={(e) => setSecret(e.target.value)}
            placeholder={hook?.hasSecret ? '•••••••• (unchanged)' : ''}
          />
        </Field>
        {hook?.hasSecret && !secret && (
          <Check checked={clearSecret} onChange={setClearSecret}>
            Remove the secret
          </Check>
        )}
        <fieldset>
          <legend className="mb-1 text-sm font-medium">Events</legend>
          <div className="grid gap-4 sm:grid-cols-2">
            {EVENT_GROUPS.map((group) => (
              <div key={group.title}>
                <div className="mb-1 text-xs font-semibold uppercase text-muted">{group.title}</div>
                <div className="space-y-1">
                  {group.events.map((event) => (
                    <Check key={event} checked={events.includes(event)} onChange={(on) => toggle(event, on)}>
                      <code className="text-xs">{event}</code>
                    </Check>
                  ))}
                </div>
              </div>
            ))}
          </div>
          {events.every((e) => e.startsWith('file.')) && events.length > 0 && (
            <p className="mt-2 text-xs text-muted">
              With only file events, the webhook fires only when at least one matching file changed.
            </p>
          )}
        </fieldset>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field label="Path filter" hint="Only files under this prefix, e.g. docs/. Empty = all files.">
            <input className={`${input} font-mono`} value={pathFilter} onChange={(e) => setPathFilter(e.target.value)} placeholder="docs/" />
          </Field>
          <Field label="Branch filter" hint="Exact branch, or a prefix ending in *, e.g. release/*. Empty = all branches.">
            <input className={`${input} font-mono`} value={branchFilter} onChange={(e) => setBranchFilter(e.target.value)} placeholder="main" />
          </Field>
        </div>
        <Check checked={enabled} onChange={setEnabled}>
          Active
        </Check>
        <MutationError error={save.error} />
        <div className="flex gap-2">
          <button type="submit" className={btnPrimary} disabled={save.isPending || events.length === 0 || !url.trim()}>
            {save.isPending ? 'Saving…' : hook ? 'Save webhook' : 'Create webhook'}
          </button>
          <button type="button" className={btn} onClick={onDone}>
            Cancel
          </button>
        </div>
      </form>
    </Box>
  )
}

function Json({ value }: { value: unknown }) {
  return (
    <pre className="max-h-72 overflow-auto rounded-md border border-line bg-inset p-2 text-xs">
      {typeof value === 'string' ? value : JSON.stringify(value, null, 2)}
    </pre>
  )
}

function DeliveryRow({ repo, hook, delivery }: { repo: string; hook: number; delivery: WebhookDelivery }) {
  const qc = useQueryClient()
  const [open, setOpen] = useState(false)
  const redeliver = useMutation({
    mutationFn: () => api.redeliver(repo, hook, delivery.id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['deliveries', repo, hook] })
      void qc.invalidateQueries({ queryKey: ['webhooks', repo] })
    },
  })
  return (
    <li className="border-b border-line last:border-b-0">
      <div className="flex flex-wrap items-center gap-2 px-3 py-2 text-sm">
        <button
          type="button"
          className="rounded p-1 text-muted hover:bg-inset"
          aria-expanded={open}
          aria-label={open ? 'Hide delivery details' : 'Show delivery details'}
          onClick={() => setOpen(!open)}
        >
          {open ? <ChevronDown className="h-4 w-4" /> : <ChevronRight className="h-4 w-4" />}
        </button>
        <Badge tone={statusTone(delivery.status)}>{delivery.status}</Badge>
        <code className="text-xs">{delivery.event}</code>
        <span className="text-xs text-muted">{delivery.responseCode ? `HTTP ${delivery.responseCode}` : 'no response'}</span>
        <span className="text-xs text-muted" title={fullDate(delivery.createdAt)}>
          {timeAgo(delivery.createdAt)} · attempt {delivery.attempts}
          {delivery.status === 'pending' && delivery.nextAttemptAt ? ` · next ${timeAgo(delivery.nextAttemptAt)}` : ''}
        </span>
        <span className="flex-1" />
        <button type="button" className={btn} disabled={redeliver.isPending} onClick={() => redeliver.mutate()}>
          <RotateCw className="h-3.5 w-3.5" aria-hidden />
          {redeliver.isPending ? 'Sending…' : 'Redeliver'}
        </button>
      </div>
      {open && (
        <div className="grid gap-3 border-t border-line bg-subtle p-3 lg:grid-cols-2">
          <div>
            <div className="mb-1 text-xs font-semibold text-muted">Payload</div>
            <Json value={delivery.payload} />
          </div>
          <div>
            <div className="mb-1 text-xs font-semibold text-muted">
              Response {delivery.responseCode ?? ''}
            </div>
            <Json value={delivery.responseBody ?? '(none)'} />
            <div className="mt-1 break-all font-mono text-xs text-muted">{delivery.deliveryId}</div>
          </div>
        </div>
      )}
      <div className="px-3">
        <MutationError error={redeliver.error} />
      </div>
    </li>
  )
}

function Deliveries({ repo, hook }: { repo: string; hook: number }) {
  const q = useQuery({
    queryKey: ['deliveries', repo, hook],
    queryFn: () => api.webhookDeliveries(repo, hook, 20),
    staleTime: 5_000,
  })
  if (q.isPending) return <Spinner />
  if (q.isError) return <ErrorBox error={q.error} />
  if (q.data.deliveries.length === 0) return <Empty>No deliveries yet. Use Test to send a ping.</Empty>
  return (
    <ul>
      {q.data.deliveries.map((d) => (
        <DeliveryRow key={d.id} repo={repo} hook={hook} delivery={d} />
      ))}
    </ul>
  )
}

function HookCard({ repo, hook, onEdit }: { repo: string; hook: Webhook; onEdit: () => void }) {
  const qc = useQueryClient()
  const [open, setOpen] = useState(false)
  const refresh = () => {
    void qc.invalidateQueries({ queryKey: ['webhooks', repo] })
    void qc.invalidateQueries({ queryKey: ['deliveries', repo, hook.id] })
  }
  const test = useMutation({ mutationFn: () => api.testWebhook(repo, hook.id), onSuccess: () => { refresh(); setOpen(true) } })
  const remove = useMutation({ mutationFn: () => api.deleteWebhook(repo, hook.id), onSuccess: refresh })
  const last = hook.lastDelivery
  return (
    <Box>
      <div className="flex flex-wrap items-center gap-3 p-3">
        <div className="min-w-0 flex-1">
          <div className="truncate font-mono text-sm font-medium">{hook.url}</div>
          <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-muted">
            <Badge tone={hook.enabled ? 'good' : 'neutral'}>{hook.enabled ? 'Active' : 'Disabled'}</Badge>
            {hook.hasSecret && <Badge>Signed</Badge>}
            {last && (
              <Badge tone={statusTone(last.status)}>
                last: {last.status}
                {last.responseCode ? ` ${last.responseCode}` : ''}
              </Badge>
            )}
            <span>{hook.events.join(', ')}</span>
            {hook.pathFilter && <span>path {hook.pathFilter}</span>}
            {hook.branchFilter && <span>branch {hook.branchFilter}</span>}
          </div>
        </div>
        <button type="button" className={btn} disabled={test.isPending} onClick={() => test.mutate()}>
          <Send className="h-3.5 w-3.5" aria-hidden />
          {test.isPending ? 'Sending…' : 'Test'}
        </button>
        <button type="button" className={btn} onClick={onEdit}>
          <Pencil className="h-3.5 w-3.5" aria-hidden />
          Edit
        </button>
        <button
          type="button"
          className={btn}
          disabled={remove.isPending}
          onClick={() => {
            if (window.confirm('Delete this webhook and its delivery history?')) remove.mutate()
          }}
        >
          <Trash2 className="h-3.5 w-3.5" aria-hidden />
          Delete
        </button>
      </div>
      <div className="px-3">
        <MutationError error={test.error ?? remove.error} />
      </div>
      <div className="border-t border-line">
        <button
          type="button"
          className="flex w-full items-center gap-1 px-3 py-1.5 text-left text-sm text-muted hover:bg-inset"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          {open ? <ChevronDown className="h-4 w-4" aria-hidden /> : <ChevronRight className="h-4 w-4" aria-hidden />}
          Recent deliveries
        </button>
        {open && <Deliveries repo={repo} hook={hook.id} />}
      </div>
    </Box>
  )
}

export default function WebhooksSettings() {
  const { key } = useRepoCtx()
  const q = useQuery({ queryKey: ['webhooks', key], queryFn: () => api.webhooks(key) })
  const [editing, setEditing] = useState<Webhook | 'new' | null>(null)

  return (
    <div className="space-y-4">
      <div className="flex items-start justify-between gap-3">
        <PageTitle title="Webhooks">
          The server POSTs a JSON payload to your URL when events happen, e.g. on every push with the full list of
          changed files.
        </PageTitle>
        {editing === null && (
          <button type="button" className={btnPrimary} onClick={() => setEditing('new')}>
            <Plus className="h-3.5 w-3.5" aria-hidden />
            Add webhook
          </button>
        )}
      </div>
      {editing !== null && (
        <WebhookForm
          key={editing === 'new' ? 'new' : editing.id}
          repo={key}
          hook={editing === 'new' ? null : editing}
          onDone={() => setEditing(null)}
        />
      )}
      {q.isPending ? (
        <Spinner />
      ) : q.isError ? (
        <ErrorBox error={q.error} />
      ) : q.data.webhooks.length === 0 ? (
        editing === null && (
          <Box>
            <Empty>No webhooks yet.</Empty>
          </Box>
        )
      ) : (
        q.data.webhooks.map((hook) => <HookCard key={hook.id} repo={key} hook={hook} onEdit={() => setEditing(hook)} />)
      )}
    </div>
  )
}
