import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, Trash2 } from 'lucide-react'
import { api } from '../lib/api'
import type { CreatedPersonalToken, PersonalToken } from '../lib/api'
import { Badge, Box, btn, btnPrimary, CopyButton, Empty, ErrorBox, input, Spinner } from '../components/ui'
import { fullDate, parseDate, timeAgo } from '../lib/format'
import { Field, MutationError, PageTitle } from './settings/shared'

const EXPIRY = [
  { label: '30 days', value: '30' },
  { label: '90 days', value: '90' },
  { label: '365 days', value: '365' },
  { label: 'Never', value: 'never' },
]

function CodeLine({ label, text }: { label: string; text: string }) {
  return (
    <div>
      <div className="mb-1 flex items-center justify-between gap-2 text-sm font-medium">
        {label}
        <CopyButton text={text} label={`Copy ${label}`} />
      </div>
      <pre className="overflow-x-auto rounded-md border border-line bg-subtle p-2 font-mono text-xs">{text}</pre>
    </div>
  )
}

function status(t: PersonalToken): { label: string; tone: 'good' | 'neutral' | 'bad' } {
  if (t.revoked) return { label: 'Revoked', tone: 'bad' }
  const exp = parseDate(t.expiresAt)
  if (exp && exp.getTime() <= Date.now()) return { label: 'Expired', tone: 'neutral' }
  return { label: 'Active', tone: 'good' }
}

function CreatedToken({ created, url, onClose }: { created: CreatedPersonalToken; url: string; onClose: () => void }) {
  const cli = `claude mcp add --transport http fullrepo ${url} --header "Authorization: Bearer ${created.rawToken}"`
  const config = JSON.stringify(
    { mcpServers: { fullrepo: { type: 'http', url, headers: { Authorization: `Bearer ${created.rawToken}` } } } },
    null,
    2,
  )
  return (
    <Box title={`Token "${created.tokenName}" created`}>
      <div className="space-y-4 p-4">
        <div className="flex gap-2 rounded-md border border-warn bg-subtle p-3 text-sm" role="alert">
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-warn" aria-hidden />
          <span>
            <strong>Copy the token now. You won&apos;t see it again.</strong> Only a hash is stored.{' '}
            {created.expiresAt ? `It expires ${fullDate(created.expiresAt)}.` : 'It never expires.'}
          </span>
        </div>
        <CodeLine label="Token" text={created.rawToken} />
        <CodeLine label="Claude Code command" text={cli} />
        <CodeLine label="JSON config" text={config} />
        <button type="button" className={btn} onClick={onClose}>
          I have copied the token
        </button>
      </div>
    </Box>
  )
}

function NewTokenForm({ onCreated }: { onCreated: (c: CreatedPersonalToken) => void }) {
  const qc = useQueryClient()
  const [name, setName] = useState('')
  const [agent, setAgent] = useState('')
  const [expiry, setExpiry] = useState('90')
  const nameOk = name.trim().length >= 3 && name.trim().length <= 100

  const create = useMutation({
    mutationFn: () =>
      api.createPersonalToken({
        tokenName: name.trim(),
        kind: 'ai',
        ...(expiry !== 'never' ? { expiresInDays: Number(expiry) } : {}),
        ...(agent.trim() ? { agent: agent.trim() } : {}),
      }),
    onSuccess: (c) => {
      void qc.invalidateQueries({ queryKey: ['personal-tokens'] })
      setName('')
      setAgent('')
      onCreated(c)
    },
  })

  return (
    <Box title="New AI token">
      <form
        className="space-y-4 p-4"
        onSubmit={(e) => {
          e.preventDefault()
          create.mutate()
        }}
      >
        <div className="grid gap-3 md:grid-cols-3">
          <Field label="Name" hint="3 to 100 characters.">
            <input className={input} value={name} maxLength={100} onChange={(e) => setName(e.target.value)} placeholder="claude-code-laptop" />
          </Field>
          <Field label="Agent (optional)" hint="For example Claude Code.">
            <input className={input} value={agent} maxLength={100} onChange={(e) => setAgent(e.target.value)} placeholder="Claude Code" />
          </Field>
          <Field label="Expires after">
            <select className={input} value={expiry} onChange={(e) => setExpiry(e.target.value)}>
              {EXPIRY.map((o) => (
                <option key={o.value} value={o.value}>
                  {o.label}
                </option>
              ))}
            </select>
          </Field>
        </div>
        <MutationError error={create.error} />
        <button type="submit" className={btnPrimary} disabled={!nameOk || create.isPending}>
          {create.isPending ? 'Creating…' : 'Create token'}
        </button>
      </form>
    </Box>
  )
}

export default function ConnectAI() {
  const url = `${window.location.origin}/mcp`
  const qc = useQueryClient()
  const list = useQuery({ queryKey: ['personal-tokens'], queryFn: () => api.personalTokens() })
  const [created, setCreated] = useState<CreatedPersonalToken | null>(null)
  const revoke = useMutation({
    mutationFn: (id: number) => api.revokePersonalToken(id),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['personal-tokens'] }),
  })

  return (
    <div className="mx-auto max-w-[1280px] space-y-6 px-4 py-6">
      <PageTitle title="Connect AI">
        Let an AI client read your repositories through MCP. Access is read-only, follows your permissions, and every call
        shows up on the repository AI activity page.
      </PageTitle>
      <Box title="MCP URL">
        <div className="p-4">
          <CodeLine label="Endpoint" text={url} />
        </div>
      </Box>
      {created && <CreatedToken created={created} url={url} onClose={() => setCreated(null)} />}
      <NewTokenForm onCreated={setCreated} />
      {list.isPending ? (
        <Spinner />
      ) : list.isError ? (
        <ErrorBox error={list.error} />
      ) : list.data.length === 0 ? (
        <Box>
          <Empty>No personal tokens.</Empty>
        </Box>
      ) : (
        <Box title="Personal tokens">
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead className="border-b border-line bg-subtle text-left text-xs text-muted">
                <tr>
                  {['Name', 'Kind', 'Created', 'Expires', 'Last used', 'Status', ''].map((h) => (
                    <th key={h} className="whitespace-nowrap px-3 py-1.5 font-medium">
                      {h}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {list.data.map((t) => {
                  const st = status(t)
                  return (
                    <tr key={t.id} className="border-b border-line align-top last:border-b-0">
                      <td className="px-3 py-2">
                        {t.tokenName}
                        <div className="font-mono text-xs text-muted">{t.tokenPrefix}…</div>
                      </td>
                      <td className="px-3 py-2">
                        <Badge tone={t.kind === 'human' ? 'neutral' : 'accent'}>{t.kind === 'human' ? 'Human' : 'AI'}</Badge>
                        {t.agent && <div className="mt-1 text-xs text-muted">{t.agent}</div>}
                      </td>
                      <td className="whitespace-nowrap px-3 py-2" title={fullDate(t.createdAt)}>
                        {timeAgo(t.createdAt)}
                      </td>
                      <td className="whitespace-nowrap px-3 py-2">{t.expiresAt ? fullDate(t.expiresAt) : 'Never'}</td>
                      <td className="whitespace-nowrap px-3 py-2">{t.lastUsedAt ? timeAgo(t.lastUsedAt) : 'Never'}</td>
                      <td className="px-3 py-2">
                        <Badge tone={st.tone}>{st.label}</Badge>
                      </td>
                      <td className="px-3 py-2 text-right">
                        <button
                          type="button"
                          className={btn}
                          disabled={t.revoked || revoke.isPending}
                          aria-label={`Revoke ${t.tokenName}`}
                          onClick={() => {
                            if (window.confirm(`Revoke token "${t.tokenName}"? Clients using it will stop working.`)) revoke.mutate(t.id)
                          }}
                        >
                          <Trash2 className="h-3.5 w-3.5" aria-hidden />
                          Revoke
                        </button>
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
          <MutationError error={revoke.error} />
        </Box>
      )}
    </div>
  )
}
