'use client'

import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import Link from 'next/link'
import { toast } from 'sonner'
import { repoPath } from '../../lib/refs'
import { findingSeverities } from '../../components/findingParts'
import { useRepoCtx } from '../../components/RepoLayout'
import { ruleLabels } from '../../components/ruleParts'
import { Box, btnPrimary, Empty, ErrorBox, input, Spinner } from '../../components/ui'
import { api, ApiError } from '../../lib/api'
import type { FindingSeverity, RepositoryRule, RuleConfig, RuleKind } from '../../lib/api'
import { fullDate } from '../../lib/format'
import { usePermissions } from '../../lib/queries'
import { Check, Field, MutationError, PageTitle } from './shared'

const fieldLabels: Record<string, string> = {
  enabled: 'Enabled',
  config: 'Configuration',
  patterns: 'Path patterns',
  branches: 'Branches',
  approvals: 'Required approvals',
  pattern: 'Commit message regex',
  severities: 'Severities',
  extraPatterns: 'Extra regex patterns',
}
const severities = Object.keys(findingSeverities) as FindingSeverity[]

function ListField({ name, values, hint }: { name: string; values: string[]; hint: string }) {
  return (
    <Field label={fieldLabels[name]} hint={hint}>
      <textarea name={name} className={input + ' font-mono'} defaultValue={values.join('\n')} rows={3} />
    </Field>
  )
}

function RuleFields({ rule }: { rule: RepositoryRule }) {
  const branches = 'One branch per line.'
  const patterns = 'One glob per line, up to 50 patterns of 512 characters each.'
  switch (rule.kind) {
    case 'blocked_paths':
      return <ListField name="patterns" values={rule.config.patterns} hint={patterns} />
    case 'protected_paths':
      return (
        <>
          <ListField name="patterns" values={rule.config.patterns} hint={patterns} />
          <ListField name="branches" values={rule.config.branches} hint={branches} />
        </>
      )
    case 'branch_review':
      return (
        <>
          <ListField name="branches" values={rule.config.branches} hint={branches} />
          <Field label={fieldLabels.approvals}>
            <input name="approvals" type="number" className={input + ' max-w-24'} min={1} max={5} step={1} required defaultValue={rule.config.approvals} />
          </Field>
        </>
      )
    case 'secret_scan':
      return <ListField name="extraPatterns" values={rule.config.extraPatterns} hint="One regex per line, up to 20. Built-in patterns are included automatically." />
    case 'commit_task_reference':
      return (
        <>
          <Field label={fieldLabels.pattern}>
            <input name="pattern" className={input + ' font-mono'} defaultValue={rule.config.pattern} />
          </Field>
          <ListField name="branches" values={rule.config.branches} hint="One branch per line. Leave blank to apply to all branches." />
        </>
      )
    case 'findings_block_merge':
      return (
        <fieldset>
          <legend className="mb-1 text-sm font-medium">{fieldLabels.severities}</legend>
          <div className="flex flex-wrap gap-x-4 gap-y-2">
            {severities.map((severity) => (
              <label key={severity} className="flex items-center gap-2 text-sm">
                <input type="checkbox" name="severities" value={severity} defaultChecked={rule.config.severities.includes(severity)} />
                {findingSeverities[severity]}
              </label>
            ))}
          </div>
        </fieldset>
      )
    case 'ai_changes_human_approval':
      return null
  }
}

function readConfig(kind: RuleKind, form: FormData): RuleConfig {
  const field = (name: string) => String(form.get(name) ?? '')
  const lines = (name: string) => field(name).split(/\r?\n/).filter((line) => line.trim() !== '')
  switch (kind) {
    case 'blocked_paths': return { patterns: lines('patterns') }
    case 'protected_paths': return { patterns: lines('patterns'), branches: lines('branches') }
    case 'branch_review': return { branches: lines('branches'), approvals: Number(field('approvals')) }
    case 'secret_scan': return { extraPatterns: lines('extraPatterns') }
    case 'commit_task_reference': return { pattern: field('pattern'), branches: lines('branches') }
    case 'findings_block_merge': return { severities: severities.filter((severity) => form.getAll('severities').includes(severity)) }
    case 'ai_changes_human_approval': return {}
  }
}

function RuleSaveError({ error }: { error: unknown }) {
  if (error instanceof ApiError && error.status === 400) {
    const field = (error.body as { field?: unknown } | null)?.field
    if (typeof field === 'string' && field) {
      const label = fieldLabels[field.replace(/^config\./, '')] ?? field
      return (
        <p className="wrap-anywhere rounded-md border border-bad bg-bad-soft p-3 text-sm" role="alert">
          <strong>{label}</strong> · {error.message}
        </p>
      )
    }
  }
  return <MutationError error={error} />
}

function RuleCard({ repo, rule }: { repo: string; rule: RepositoryRule }) {
  const [enabled, setEnabled] = useState(rule.enabled)
  const queryClient = useQueryClient()
  const queryKey = ['repo-rules', repo]
  const save = useMutation({
    mutationFn: (config: RuleConfig) => api.updateRule(repo, rule.kind, { enabled, config }),
    onSuccess: (updated) => {
      toast.success('Repository rule saved')
      queryClient.setQueryData<{ rules: RepositoryRule[] }>(queryKey, (data) =>
        data && { rules: data.rules.map((item) => item.kind === updated.kind ? updated : item) },
      )
      void queryClient.invalidateQueries({ queryKey: ['pull-checks', repo] })
    },
  })

  return (
    <Box title={ruleLabels[rule.kind]}>
      <form className="space-y-3 p-3" onSubmit={(event) => {
        event.preventDefault()
        if (!save.isPending) save.mutate(readConfig(rule.kind, new FormData(event.currentTarget)))
      }}>
        <p className="text-sm">{rule.description}</p>
        <p className="wrap-anywhere text-xs text-muted">
          {rule.updatedAt ? (
            <>Last changed <time dateTime={rule.updatedAt}>{fullDate(rule.updatedAt)}</time>
              {rule.updatedBy != null && ' by ' + (typeof rule.updatedBy === 'number' ? 'user #' + rule.updatedBy : rule.updatedBy)}
            </>
          ) : 'Never changed'}
        </p>
        <fieldset disabled={save.isPending} className="space-y-3">
          <Check checked={enabled} onChange={setEnabled}>Enabled</Check>
          <RuleFields rule={rule} />
        </fieldset>
        <RuleSaveError error={save.error} />
        <button type="submit" className={btnPrimary} disabled={save.isPending}>
          {save.isPending ? 'Saving…' : 'Save rule'}
        </button>
      </form>
    </Box>
  )
}

export default function RulesSettings() {
  const { key } = useRepoCtx()
  const permissions = usePermissions(key)
  const canManage = permissions.data?.permissions.canManageRepo === true
  const rules = useQuery({ queryKey: ['repo-rules', key], queryFn: () => api.rules(key), enabled: canManage })

  if (permissions.isPending) return <Spinner />
  if (permissions.isError) return <ErrorBox error={permissions.error} />
  if (!canManage) return <Box><Empty>You need the manage permission to change repository rules.</Empty></Box>

  return (
    <div className="space-y-3">
      <PageTitle title="Rules">
        Repository rules apply to everyone. Use <Link href={`${repoPath(key)}/settings/protected-paths`}>Protected paths</Link> for path access by user or token.
      </PageTitle>
      {rules.isPending ? <Spinner /> : rules.isError ? <ErrorBox error={rules.error} /> : (
        rules.data.rules.map((rule) => <RuleCard key={JSON.stringify([key, rule])} repo={key} rule={rule} />)
      )}
    </div>
  )
}
