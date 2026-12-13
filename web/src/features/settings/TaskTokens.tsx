'use client'

import { useEffect, useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, Trash2, X } from 'lucide-react'
import Link from 'next/link'
import { api, ApiError } from '../../lib/api'
import type { CreatedTaskToken, FinishedTaskToken, TaskFinishStatus, TaskToken, TokenKind } from '../../lib/api'
import { useRepoCtx } from '../../components/RepoLayout'
import { taskFinishLabels, TaskTokenStatusBadge } from '../../components/taskParts'
import { Badge, Box, btn, btnPrimary, CopyButton, Empty, ErrorBox, input, Spinner } from '../../components/ui'
import { fullDate, timeAgo } from '../../lib/format'
import { docsUrl, isTaskRef, tasksUrl, treeUrl } from '../../lib/refs'
import { Check, Field, MutationError, PageTitle, PathPicker } from './shared'

const PRESETS = [
  { label: '1 hour', minutes: 60 },
  { label: '2 hours', minutes: 120 },
  { label: '8 hours', minutes: 480 },
  { label: '1 day', minutes: 1440 },
  { label: '7 days', minutes: 10080 },
]
const MAX_MINUTES = 10080
const MAX_PATHS = 50
const MAX_SUMMARY_LENGTH = 50_000

function CodeLine({ label, text }: { label: string; text: string }) {
  return (
    <div>
      <div className="mb-1 flex items-center justify-between text-sm font-medium">
        {label}
        <CopyButton text={text} label={`Copy ${label}`} />
      </div>
      <pre className="overflow-x-auto rounded-md border border-line bg-subtle p-2 font-mono text-xs">{text}</pre>
    </div>
  )
}

function CreatedToken({ created, repo, onClose }: { created: CreatedTaskToken; repo: string; onClose: () => void }) {
  const origin = window.location.origin
  const setup = [
    `export FULLREPO_EMAIL='${created.email}'`,
    `export FULLREPO_TOKEN='${created.token}'`,
    `fr clone ${origin} ${repo}`,
  ].join('\n')
  const curl = `curl -u '${created.email}:${created.token}' \\\n  '${origin}/api/repositories/${repo}/path-rules/effective'`
  return (
    <Box title={<span className="wrap-anywhere">Token &quot;{created.name}&quot; created</span>}>
      <div className="space-y-4 p-4">
        <div className="flex gap-2 rounded-md border border-warn bg-subtle p-3 text-sm" role="alert">
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-warn" aria-hidden />
          <span>
            <strong>Copy the token now. You won&apos;t see it again.</strong> Only a hash is stored. It expires{' '}
            {fullDate(created.expiresAt)}.
          </span>
        </div>
        {created.branch && (
          <p className="text-sm">
            Branch <Link href={treeUrl(repo, created.branch)} className="wrap-anywhere font-mono">{created.branch}</Link>
          </p>
        )}
        <CodeLine label="Token" text={created.token} />
        <CodeLine label="fr setup" text={setup} />
        <CodeLine label="curl example (Basic auth, email:token)" text={curl} />
        <button type="button" className={btn} onClick={onClose}>
          I have copied the token
        </button>
      </div>
    </Box>
  )
}

function NewTokenForm({ repo, branch, onCreated }: { repo: string; branch: string; onCreated: (c: CreatedTaskToken) => void }) {
  const qc = useQueryClient()
  const { perms, refs } = useRepoCtx()
  const [name, setName] = useState('')
  const [taskRef, setTaskRef] = useState('')
  const [from, setFrom] = useState('')
  const [preset, setPreset] = useState('120')
  const [custom, setCustom] = useState('')
  const [paths, setPaths] = useState<string[]>([])
  const [pathText, setPathText] = useState('')
  const [picking, setPicking] = useState(false)
  const [canMerge, setCanMerge] = useState(false)
  const [kind, setKind] = useState<TokenKind>('ai')
  const [agent, setAgent] = useState('')

  const minutes = preset === 'custom' ? Number(custom) : Number(preset)
  const minutesOk = Number.isInteger(minutes) && minutes >= 1 && minutes <= MAX_MINUTES
  const taskRefOk = !taskRef || isTaskRef(taskRef)
  const taskBranch = `ai/${taskRef}`
  const startingRef = taskRef && taskRefOk ? from.trim() || branch : branch
  const pickerRef = Object.hasOwn(refs?.branches ?? {}, taskBranch) ? taskBranch : startingRef
  const canCreate = !!name.trim() && minutesOk && paths.length > 0 && taskRefOk
  const addPath = (p: string) => {
    const v = p.trim()
    if (v && !paths.includes(v) && paths.length < MAX_PATHS) setPaths([...paths, v])
    setPathText('')
  }

  const create = useMutation({
    mutationFn: () => api.createTaskToken(repo, {
      name: name.trim(),
      ttlMinutes: minutes,
      writablePaths: paths,
      canMerge,
      kind,
      ...(kind === 'ai' && agent.trim() ? { agent: agent.trim() } : {}),
      ...(taskRef ? { taskRef, from: from.trim() || undefined } : {}),
    }),
    onSuccess: (c) => {
      void qc.invalidateQueries({ queryKey: ['task-tokens', repo] })
      void qc.invalidateQueries({ queryKey: ['repo-tokens', repo] })
      if (c.taskRef) {
        void qc.invalidateQueries({ queryKey: ['tasks', repo] })
        void qc.invalidateQueries({ queryKey: ['refs', repo] })
        void qc.invalidateQueries({ queryKey: ['branches', repo] })
      }
      setName('')
      setTaskRef('')
      setFrom('')
      setPaths([])
      setCanMerge(false)
      onCreated(c)
    },
  })

  return (
    <Box title="New task token">
      <form
        className="space-y-4 p-4"
        onSubmit={(e) => {
          e.preventDefault()
          if (canCreate && !create.isPending) create.mutate()
        }}
      >
        <div className="grid gap-3 md:grid-cols-2">
          <Field label="Name">
            <input className={input} value={name} onChange={(e) => setName(e.target.value)} placeholder="task-123" />
          </Field>
          <Field label="Expires after" hint={`Maximum ${MAX_MINUTES} minutes (7 days).`}>
            <div className="flex gap-2">
              <select className={input} value={preset} onChange={(e) => setPreset(e.target.value)}>
                {PRESETS.map((p) => (
                  <option key={p.minutes} value={p.minutes}>
                    {p.label}
                  </option>
                ))}
                <option value="custom">Custom (minutes)</option>
              </select>
              {preset === 'custom' && (
                <input
                  className={input}
                  type="number"
                  min={1}
                  max={MAX_MINUTES}
                  value={custom}
                  onChange={(e) => setCustom(e.target.value)}
                  aria-label="Custom expiry in minutes"
                />
              )}
            </div>
          </Field>
        </div>
        <div className="grid gap-3 md:grid-cols-2">
          <Field label="Task reference (optional)">
            <input
              className={input}
              value={taskRef}
              onChange={(event) => setTaskRef(event.target.value)}
              aria-invalid={!taskRefOk}
              aria-describedby="task-reference-hint"
              placeholder="MT-227"
            />
            <span id="task-reference-hint" className={`mt-1 block text-xs ${taskRefOk ? 'text-muted' : 'text-bad'}`}>
              Use 1–100 letters (A–Z), digits, dots, underscores or hyphens. Start with a letter or digit.
            </span>
          </Field>
          <Field label="Start from" hint="Used when creating a task branch. An existing task branch is reused.">
            <input
              className={input}
              value={from}
              onChange={(event) => setFrom(event.target.value)}
              disabled={!taskRef}
              placeholder={branch}
            />
          </Field>
        </div>
        <div className="grid gap-3 md:grid-cols-2">
          <Field label="Kind" hint="AI tokens are tracked in AI activity.">
            <select className={input} value={kind} onChange={(e) => setKind(e.target.value as TokenKind)}>
              <option value="ai">AI</option>
              <option value="human">Human</option>
            </select>
          </Field>
          {kind === 'ai' && (
            <Field label="Agent (optional)" hint="For example Claude Opus 5.5.">
              <input
                className={input}
                value={agent}
                maxLength={100}
                onChange={(e) => setAgent(e.target.value)}
                placeholder="Claude Opus 5.5"
              />
            </Field>
          )}
        </div>
        <Field label="Writable paths" hint="The token can change only these. A folder ends with / (src/), a file does not. Reading stays unrestricted.">
          <div className="flex flex-wrap items-center gap-2">
            <input
              className={`${input} min-w-32 flex-1 font-mono`}
              value={pathText}
              onChange={(e) => setPathText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault()
                  addPath(pathText)
                }
              }}
              placeholder="public_html/src/"
            />
            <button type="button" className={btn} onClick={() => addPath(pathText)} disabled={!pathText.trim()}>
              Add
            </button>
            <button type="button" className={btn} onClick={() => setPicking(!picking)}>
              {picking ? 'Close picker' : 'Pick from tree'}
            </button>
          </div>
        </Field>
        {picking && <PathPicker key={pickerRef} repo={repo} branch={pickerRef} onPick={addPath} />}
        {paths.length > 0 && (
          <ul className="flex flex-wrap gap-2">
            {paths.map((p) => (
              <li key={p} className="inline-flex max-w-full items-center gap-1 rounded-full border border-line px-2 py-0.5 font-mono text-xs">
                <span className="wrap-anywhere">{p}</span>
                <button className="shrink-0" type="button" aria-label={`Remove ${p}`} onClick={() => setPaths(paths.filter((x) => x !== p))}>
                  <X className="h-3 w-3" />
                </button>
              </li>
            ))}
          </ul>
        )}
        <Check checked={canMerge} onChange={setCanMerge} disabled={perms ? !perms.permissions.canMerge : false}>
          Allow merge (only if you can merge yourself)
        </Check>
        <MutationError error={create.error} />
        <button type="submit" className={btnPrimary} disabled={!canCreate || create.isPending}>
          {create.isPending ? 'Creating…' : 'Create token'}
        </button>
      </form>
    </Box>
  )
}

function FinishTokenForm({
  repo, token, onFinished, onClose,
}: {
  repo: string
  token: TaskToken
  onFinished: (result: FinishedTaskToken) => void
  onClose: () => void
}) {
  const qc = useQueryClient()
  const [status, setStatus] = useState<TaskFinishStatus>('done')
  const [summary, setSummary] = useState('')
  const statusInput = useRef<HTMLSelectElement>(null)
  useEffect(() => { statusInput.current?.focus() }, [])
  const finish = useMutation({
    mutationFn: () => api.finishTaskToken(repo, token.id, { status, summary }),
    onSuccess: onFinished,
    onError: (error) => {
      if (alreadyFinished(error)) {
        void qc.invalidateQueries({ queryKey: ['task-tokens', repo] })
        void qc.invalidateQueries({ queryKey: ['repo-tokens', repo] })
        void qc.invalidateQueries({ queryKey: ['tasks', repo] })
        void qc.invalidateQueries({ queryKey: ['docs', repo] })
      }
    },
  })
  const conflict = alreadyFinished(finish.error)
  const canFinish = summary.length >= 1 && summary.length <= MAX_SUMMARY_LENGTH && !finish.isPending && !conflict

  return (
    <Box title={<span className="wrap-anywhere">Finish {token.name}</span>}>
      <form
        className="space-y-3 p-4"
        onSubmit={(event) => {
          event.preventDefault()
          if (canFinish) finish.mutate()
        }}
      >
        <p className="text-sm text-muted">Finishing saves a report and revokes this token and its child tokens.</p>
        <Field label="Finish status">
          <select
            ref={statusInput}
            className={`${input} max-w-xs`}
            value={status}
            onChange={(event) => setStatus(event.target.value as TaskFinishStatus)}
            disabled={finish.isPending || conflict}
          >
            {Object.entries(taskFinishLabels).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
          </select>
        </Field>
        <Field label="Markdown summary" hint="1–50,000 characters.">
          <textarea
            className={input}
            rows={6}
            required
            maxLength={MAX_SUMMARY_LENGTH}
            value={summary}
            onChange={(event) => setSummary(event.target.value)}
            readOnly={finish.isPending || conflict}
          />
        </Field>
        {conflict ? (
          <p role="alert" className="text-sm text-bad">This token has already been finished or revoked.</p>
        ) : <MutationError error={finish.error} />}
        <div className="flex flex-wrap gap-2">
          <button type="submit" className={btnPrimary} disabled={!canFinish}>
            {finish.isPending ? 'Finishing…' : 'Finish task token'}
          </button>
          <button type="button" className={btn} onClick={onClose} disabled={finish.isPending}>Close</button>
        </div>
      </form>
    </Box>
  )
}

function alreadyFinished(error: unknown) {
  return error instanceof ApiError && error.status === 409 && error.code === 'task_already_finished'
}

function TaskTokensSettings() {
  const { key, info, perms } = useRepoCtx()
  const qc = useQueryClient()
  const list = useQuery({ queryKey: ['task-tokens', key], queryFn: () => api.taskTokens(key) })
  const [created, setCreated] = useState<CreatedTaskToken | null>(null)
  const [finishing, setFinishing] = useState<TaskToken | null>(null)
  const [report, setReport] = useState<FinishedTaskToken['report'] | null>(null)

  const refreshTokens = () => {
    void qc.invalidateQueries({ queryKey: ['task-tokens', key] })
    void qc.invalidateQueries({ queryKey: ['repo-tokens', key] })
    void qc.invalidateQueries({ queryKey: ['tasks', key] })
  }
  const revoke = useMutation({
    mutationFn: (id: number) => api.revokeTaskToken(key, id),
    onSuccess: refreshTokens,
  })

  return (
    <div className="space-y-6">
      <PageTitle title="Task tokens">
        Short-lived tokens for AI tasks. A task token can change only the paths you choose, can never exceed your own
        access, and reading stays unrestricted. Finish a linked token to save a task report.
      </PageTitle>
      {created && <CreatedToken created={created} repo={key} onClose={() => setCreated(null)} />}
      {perms?.permissions.canPush && <NewTokenForm repo={key} branch={info.defaultBranch} onCreated={setCreated} />}
      {report && (
        <p role="status" className="text-sm">
          Task token finished. <Link href={docsUrl(key, report.pageId, `?version=${report.version}`)}>View report (version {report.version})</Link>
        </p>
      )}
      {finishing && (
        <FinishTokenForm
          repo={key}
          token={finishing}
          onClose={() => setFinishing(null)}
          onFinished={({ token, report }) => {
            qc.setQueryData(['task-tokens', key], (data: { tokens: TaskToken[] } | undefined) =>
              data && { tokens: data.tokens.map((item) => item.id === token.id ? token : item) },
            )
            refreshTokens()
            void qc.invalidateQueries({ queryKey: ['docs', key] })
            setReport(report)
            setFinishing(null)
          }}
        />
      )}
      {list.isPending ? (
        <Spinner />
      ) : list.isError ? (
        <ErrorBox error={list.error} />
      ) : list.data.tokens.length === 0 ? (
        <Box>
          <Empty>No task tokens.</Empty>
        </Box>
      ) : (
        <Box title="Tokens">
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead className="border-b border-line bg-subtle text-left text-xs text-muted">
                <tr>
                  {['Name', 'Task reference', 'Branch', 'Kind', 'Owner', 'Writable paths', 'Merge', 'Created', 'Expires', 'Last used', 'Status', 'Parent', 'Actions'].map((h) => (
                    <th key={h} scope="col" className="whitespace-nowrap px-3 py-1.5 font-medium">
                      {h}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {list.data.tokens.map((t) => (
                  <tr key={t.id} className="border-b border-line align-top last:border-b-0">
                    <td className="px-3 py-2">
                      {t.name}
                      <div className="font-mono text-xs text-muted">{t.prefix}…</div>
                    </td>
                    <td className="min-w-28 wrap-anywhere px-3 py-2">
                      {t.taskRef ? <Link href={tasksUrl(key, t.taskRef)}>{t.taskRef}</Link> : '—'}
                    </td>
                    <td className="min-w-28 wrap-anywhere px-3 py-2 font-mono text-xs">
                      {t.branch ? <Link href={treeUrl(key, t.branch)}>{t.branch}</Link> : '—'}
                    </td>
                    <td className="px-3 py-2">
                      <Badge tone={t.kind === 'human' ? 'neutral' : 'accent'}>{t.kind === 'human' ? 'Human' : 'AI'}</Badge>
                      {t.agent && <div className="mt-1 text-xs text-muted">{t.agent}</div>}
                    </td>
                    <td className="px-3 py-2">{t.ownerEmail}</td>
                    <td className="px-3 py-2 font-mono text-xs">
                      {t.writablePaths.map((p) => (
                        <div key={p}>{p}</div>
                      ))}
                      </td>
                      <td className="px-3 py-2">{t.canMerge ? 'Yes' : 'No'}</td>
                      <td className="whitespace-nowrap px-3 py-2" title={fullDate(t.createdAt)}>
                        {timeAgo(t.createdAt)}
                      </td>
                      <td className="whitespace-nowrap px-3 py-2">{fullDate(t.expiresAt)}</td>
                      <td className="whitespace-nowrap px-3 py-2">{t.lastUsedAt ? timeAgo(t.lastUsedAt) : 'Never'}</td>
                      <td className="px-3 py-2">
                        <TaskTokenStatusBadge token={t} />
                        {t.finishedAt && (
                          <time className="mt-1 block whitespace-nowrap text-xs text-muted" dateTime={t.finishedAt}>
                            {fullDate(t.finishedAt)}
                          </time>
                        )}
                      </td>
                      <td className="px-3 py-2">{t.parentTokenId !== null ? `#${t.parentTokenId}` : '-'}</td>
                      <td className="space-y-1 px-3 py-2 text-right">
                        {t.taskRef && !t.revoked && !t.finishedAt && (
                          <button
                            type="button"
                            className={btn}
                            disabled={!!finishing || revoke.isPending}
                            aria-label={`Finish ${t.name}`}
                            onClick={() => {
                              setReport(null)
                              setFinishing(t)
                            }}
                          >
                            Finish
                          </button>
                        )}
                        <button
                          type="button"
                          className={btn}
                          disabled={t.revoked || !!finishing || revoke.isPending}
                          aria-label={`Revoke ${t.name}`}
                          onClick={() => {
                            if (window.confirm(`Revoke token "${t.name}"? Child tokens are revoked too.`)) revoke.mutate(t.id)
                          }}
                        >
                          <Trash2 className="h-3.5 w-3.5" aria-hidden />
                          Revoke
                        </button>
                      </td>
                    </tr>
                ))}
              </tbody>
            </table>
          </div>
          <MutationError error={revoke.error} />
        </Box>
      )}
    </div>
  )
}

export default function TaskTokens() {
  const { key } = useRepoCtx()
  return <TaskTokensSettings key={key} />
}
