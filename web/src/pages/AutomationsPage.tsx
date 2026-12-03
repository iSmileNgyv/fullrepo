import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import { runName, RunCard } from '../components/automationRuns'
import { runStatuses } from '../components/automationParts'
import { useRepoCtx } from '../components/RepoLayout'
import { Box, btn, Empty, ErrorBox, input, Spinner } from '../components/ui'
import { api } from '../lib/api'
import type { AutomationRunStatus } from '../lib/api'
import { repoPath } from '../lib/refs'

const PAGE = 30

export default function AutomationsPage() {
  const { key, perms } = useRepoCtx()
  const qc = useQueryClient()
  const [status, setStatus] = useState<AutomationRunStatus | ''>('')
  const [automationId, setAutomationId] = useState('')
  const [limit, setLimit] = useState(PAGE)
  const canManage = perms?.permissions.canManageRepo === true
  const automations = useQuery({ queryKey: ['automations', key], queryFn: () => api.automations(key) })
  const filters = { status: status || undefined, automationId: automationId ? Number(automationId) : undefined, limit }
  const runs = useQuery({
    queryKey: ['automation-runs', key, filters],
    queryFn: () => api.automationRuns(key, filters),
    refetchInterval: 15_000,
  })
  const cancel = useMutation({
    mutationFn: (id: number) => api.cancelAutomationRun(key, id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['automation-runs', key] })
      void qc.invalidateQueries({ queryKey: ['automations', key] })
    },
  })
  const names = new Map((automations.data ?? []).map((a) => [a.id, a.name]))

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <h1 className="text-lg font-semibold">Automations</h1>
        <span className="flex-1" />
        {canManage && <Link to={`${repoPath(key)}/settings/automations`} className={btn + ' hover:no-underline'}>Manage automations</Link>}
      </div>
      <p className="text-sm text-muted">Run history. Runs are executed by external agents that claim them through MCP or a webhook; see docs/AUTOMATION.md.</p>
      <Box title="Filters">
        <div className="grid gap-3 p-3 sm:grid-cols-2">
          <label className="min-w-0 text-sm font-medium">
            Status
            <select className={`mt-1 ${input}`} value={status} onChange={(e) => { setStatus(e.target.value as AutomationRunStatus | ''); setLimit(PAGE) }}>
              <option value="">All statuses</option>
              {Object.entries(runStatuses).map(([v, l]) => <option key={v} value={v}>{l}</option>)}
            </select>
          </label>
          <label className="min-w-0 text-sm font-medium">
            Automation
            <select className={`mt-1 ${input}`} value={automationId} onChange={(e) => { setAutomationId(e.target.value); setLimit(PAGE) }}>
              <option value="">All automations</option>
              {(automations.data ?? []).map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
            </select>
          </label>
        </div>
      </Box>
      {cancel.isError && <ErrorBox error={cancel.error} />}
      <Box title="Runs">
        {runs.isPending ? <Spinner /> : runs.isError ? <ErrorBox error={runs.error} /> : runs.data.length === 0 ? (
          <Empty>No runs match these filters.</Empty>
        ) : (
          <>
            <ul>
              {runs.data.map((run) => (
                <RunCard
                  key={run.id}
                  repo={key}
                  run={run}
                  name={runName(run, names)}
                  canCancel={canManage}
                  cancelling={cancel.isPending}
                  onCancel={() => cancel.mutate(run.id)}
                />
              ))}
            </ul>
            {runs.data.length >= limit && (
              <div className="border-t border-line p-3 text-center">
                <button type="button" className={btn} onClick={() => setLimit(limit + PAGE)} disabled={runs.isFetching}>Load more</button>
              </div>
            )}
          </>
        )}
      </Box>
    </div>
  )
}
