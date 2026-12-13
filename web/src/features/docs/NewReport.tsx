'use client'

import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useRouter } from 'next/navigation'
import { useRepoCtx } from '../../components/RepoLayout'
import { btn, btnPrimary, Empty, ErrorBox, input, Spinner, PageHeader } from '../../components/ui'
import { api } from '../../lib/api'
import { docsUrl } from '../../lib/refs'
import { StatsCard } from './StatsCard'

type Preset = '7' | '30' | 'custom'

const iso = (d: Date) => d.toISOString().slice(0, 10)
function daysAgo(n: number) {
  const d = new Date()
  d.setUTCDate(d.getUTCDate() - n)
  return iso(d)
}

export default function NewReport() {
  const { key: repo, perms } = useRepoCtx()
  const { push: navigate } = useRouter()
  const client = useQueryClient()
  const [preset, setPreset] = useState<Preset>('7')
  const [customFrom, setCustomFrom] = useState(daysAgo(6))
  const [customTo, setCustomTo] = useState(daysAgo(0))
  const [title, setTitle] = useState('')
  const [commentary, setCommentary] = useState('')

  const to = preset === 'custom' ? customTo : daysAgo(0)
  const from = preset === 'custom' ? customFrom : daysAgo(preset === '7' ? 6 : 29)
  const validRange = /^\d{4}-\d{2}-\d{2}$/.test(from) && /^\d{4}-\d{2}-\d{2}$/.test(to) && from <= to

  const stats = useQuery({
    queryKey: ['stats', repo, from, to],
    queryFn: () => api.getStats(repo, from, to),
    enabled: validRange,
  })
  const save = useMutation({
    mutationFn: () =>
      api.writeReport(repo, { from, to, commentary: commentary.trim(), ...(title.trim() ? { title: title.trim() } : {}) }),
    onSuccess: async (page) => {
      await client.invalidateQueries({ queryKey: ['docs', repo] })
      navigate(docsUrl(repo, page.id))
    },
  })

  if (perms?.permissions.canPush !== true) return <Empty>You need push permission to write reports.</Empty>

  const presetBtn = (value: Preset, label: string) => (
    <button
      type="button"
      className={`${btn} ${preset === value ? 'border-accent font-semibold' : ''}`}
      aria-pressed={preset === value}
      onClick={() => setPreset(value)}
    >
      {label}
    </button>
  )

  return (
    <form
      className="space-y-4"
      onSubmit={(event) => {
        event.preventDefault()
        if (validRange && commentary.trim() && !save.isPending) save.mutate()
      }}
    >
      <PageHeader title="New report" subtitle="A dated report built from repository numbers" />
      <div className="space-y-2">
        <div className="text-sm font-medium">Period (UTC days, inclusive)</div>
        <div className="flex flex-wrap gap-2">
          {presetBtn('7', 'Last 7 days')}
          {presetBtn('30', 'Last 30 days')}
          {presetBtn('custom', 'Custom')}
        </div>
        {preset === 'custom' ? (
          <div className="flex flex-wrap gap-3 text-sm">
            <label>From <input type="date" className={`${input} w-auto`} value={customFrom} max={customTo} onChange={(e) => setCustomFrom(e.target.value)} /></label>
            <label>To <input type="date" className={`${input} w-auto`} value={customTo} min={customFrom} onChange={(e) => setCustomTo(e.target.value)} /></label>
          </div>
        ) : (
          <div className="text-sm text-muted">{from} – {to}</div>
        )}
        {!validRange && <p className="text-sm text-bad">Pick a valid period where From is not after To.</p>}
      </div>
      {validRange && (stats.isPending ? <Spinner label="Computing numbers" /> : stats.isError ? <ErrorBox error={stats.error} /> : <StatsCard stats={stats.data} />)}
      <label className="block text-sm font-medium">
        Title (optional)
        <input className={`mt-1 block ${input}`} maxLength={200} placeholder={`Report ${from} – ${to}`} value={title} onChange={(e) => setTitle(e.target.value)} disabled={save.isPending} />
      </label>
      <label className="block text-sm font-medium">
        Commentary (Markdown)
        <textarea className={`mt-1 block ${input}`} rows={10} maxLength={50000} required value={commentary} onChange={(e) => setCommentary(e.target.value)} disabled={save.isPending} />
      </label>
      <p className="text-xs text-muted">
        Or ask your AI to write it with the <code>write_report</code> MCP tool. FullRepo attaches the numbers above itself;
        saving the same period again adds a new version of the report.
      </p>
      <div className="flex gap-2">
        <button type="submit" className={btnPrimary} disabled={save.isPending || !validRange || !commentary.trim()}>
          {save.isPending ? 'Saving…' : 'Save report'}
        </button>
        <button type="button" className={btn} onClick={() => navigate(docsUrl(repo))} disabled={save.isPending}>Cancel</button>
      </div>
      {save.isError && <ErrorBox error={save.error} />}
    </form>
  )
}
