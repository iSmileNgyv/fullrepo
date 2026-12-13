'use client'

import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { api, ApiError } from '../../lib/api'
import type { RepoSettings } from '../../lib/api'
import { useRepoCtx } from '../../components/RepoLayout'
import { Badge, Box, Empty, ErrorBox, Spinner } from '../../components/ui'
import { Check, MutationError, PageTitle } from './shared'

const OPTIONS: { key: keyof RepoSettings; label: string; hint: string }[] = [
  {
    key: 'releaseEnabled',
    label: 'Release mode',
    hint: 'The default branch only changes through merges. Turning this on or off deletes existing releases (published ones must be withdrawn first).',
  },
  { key: 'taskRequired', label: 'Require a task for releases', hint: 'Releases must reference issue keys.' },
  { key: 'autoIncrement', label: 'Increment versions automatically', hint: 'Suggest the next version from the last release.' },
  { key: 'enforceSemanticVersioning', label: 'Enforce semantic versioning', hint: 'Versions must look like 1.2.3.' },
]

export default function ReleasesSettings() {
  const { key } = useRepoCtx()
  const qc = useQueryClient()
  const settings = useQuery({ queryKey: ['settings', key], queryFn: () => api.settings(key) })
  const integrations = useQuery({ queryKey: ['task-integrations'], queryFn: api.taskIntegrations, retry: false })
  const save = useMutation({
    // The server refuses to delete releases unless asked explicitly (409 releases_exist): only then,
    // after the person confirms, is the change sent again with deleteReleases.
    mutationFn: async (body: Partial<RepoSettings>) => {
      try {
        return await api.updateSettings(key, body)
      } catch (e) {
        if (
          e instanceof ApiError &&
          e.code === 'releases_exist' &&
          window.confirm(`${e.message}\n\nDelete them permanently and change release mode?`)
        ) {
          return api.updateSettings(key, { ...body, deleteReleases: true })
        }
        throw e
      }
    },
    onSuccess: (data) => {
      qc.setQueryData(['settings', key], data)
      void qc.invalidateQueries({ queryKey: ['repo', key] })
      void qc.invalidateQueries({ queryKey: ['releases', key] })
    },
  })

  return (
    <div className="space-y-6">
      <div>
        <PageTitle title="Releases & integrations" />
        {settings.isPending ? (
          <Spinner />
        ) : settings.isError ? (
          <ErrorBox error={settings.error} />
        ) : (
          <Box title="Release settings">
            <div className="space-y-4 p-4">
              {OPTIONS.map(({ key: option, label, hint }) => (
                <div key={option}>
                  <Check
                    checked={settings.data[option]}
                    disabled={save.isPending}
                    onChange={(v) => save.mutate({ [option]: v })}
                  >
                    <span className="font-medium">{label}</span>
                  </Check>
                  <p className="ml-6 text-xs text-muted">{hint}</p>
                </div>
              ))}
              <MutationError error={save.error} />
            </div>
          </Box>
        )}
      </div>
      <Box title="Task integrations">
        {integrations.isPending ? (
          <Spinner />
        ) : integrations.isError ? (
          <ErrorBox error={integrations.error} />
        ) : integrations.data.length === 0 ? (
          <Empty>No Jira or generic task integrations are configured on this server.</Empty>
        ) : (
          <ul>
            {integrations.data.map((i) => (
              <li key={i.id} className="flex items-center gap-3 border-b border-line px-3 py-2 last:border-b-0">
                <span className="font-medium">{i.name}</span>
                <Badge>{i.type === 'JIRA' ? 'Jira' : 'Generic'}</Badge>
                <Badge tone={i.enabled ? 'good' : 'neutral'}>{i.enabled ? 'Enabled' : 'Disabled'}</Badge>
              </li>
            ))}
          </ul>
        )}
        <p className="border-t border-line px-3 py-2 text-xs text-muted">
          Integrations are shared by the whole server and are managed through the API.
        </p>
      </Box>
    </div>
  )
}
