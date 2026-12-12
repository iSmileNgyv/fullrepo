'use client'

import { useState } from 'react'
import { useRouter } from 'next/navigation'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { api } from '../../lib/api'
import { useRepoCtx } from '../../components/RepoLayout'
import { Box, btn, btnPrimary, input } from '../../components/ui'
import { Field, MutationError, PageTitle } from './shared'

export default function GeneralSettings() {
  const { key, info, refs } = useRepoCtx()
  const qc = useQueryClient()
  const { push: navigate } = useRouter()
  const [name, setName] = useState(info.name)
  const [description, setDescription] = useState(info.description ?? '')
  const [isPrivate, setPrivate] = useState(info.privateRepo)
  const [branch, setBranch] = useState(info.defaultBranch)
  const [saved, setSaved] = useState(false)
  const [confirm, setConfirm] = useState('')

  const branches = Object.keys(refs?.branches ?? {})
  if (!branches.includes(info.defaultBranch)) branches.unshift(info.defaultBranch)

  const save = useMutation({
    mutationFn: () =>
      api.updateRepository(key, { name, description, privateRepo: isPrivate, defaultBranch: branch }),
    onSuccess: () => {
      setSaved(true)
      void qc.invalidateQueries({ queryKey: ['repo', key] })
      void qc.invalidateQueries({ queryKey: ['refs', key] })
      void qc.invalidateQueries({ queryKey: ['repos'] })
    },
  })
  const remove = useMutation({
    mutationFn: () => api.deleteRepository(key),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['repos'] })
      qc.removeQueries({ queryKey: ['repo', key] })
      navigate('/')
    },
  })

  return (
    <div className="space-y-6">
      <div>
        <PageTitle title="General" />
        <Box>
          <form
            className="space-y-4 p-4"
            onSubmit={(e) => {
              e.preventDefault()
              setSaved(false)
              save.mutate()
            }}
          >
            <Field label="Repository name" hint={`The URL key stays "${key}".`}>
              <input className={input} value={name} onChange={(e) => setName(e.target.value)} required />
            </Field>
            <Field label="Description">
              <textarea
                className={input}
                rows={3}
                maxLength={500}
                value={description}
                onChange={(e) => setDescription(e.target.value)}
              />
            </Field>
            <Field label="Visibility">
              <select
                className={input}
                value={isPrivate ? 'private' : 'public'}
                onChange={(e) => setPrivate(e.target.value === 'private')}
              >
                <option value="private">Private</option>
                <option value="public">Public</option>
              </select>
            </Field>
            <Field label="Default branch">
              <select className={input} value={branch} onChange={(e) => setBranch(e.target.value)}>
                {branches.map((b) => (
                  <option key={b} value={b}>
                    {b}
                  </option>
                ))}
              </select>
            </Field>
            <MutationError error={save.error} />
            <div className="flex items-center gap-3">
              <button type="submit" className={btnPrimary} disabled={save.isPending}>
                {save.isPending ? 'Saving…' : 'Save changes'}
              </button>
              {saved && !save.isPending && <span className="text-sm text-good">Saved.</span>}
            </div>
          </form>
        </Box>
      </div>

      <Box title={<span className="text-bad">Danger zone</span>} className="border-bad">
        <div className="space-y-3 p-4">
          <p className="text-sm">
            Deleting a repository removes all commits, branches, tags, releases and files. This cannot be
            undone.
          </p>
          <Field label={`Type "${info.name}" to confirm`}>
            <input
              className={input}
              value={confirm}
              onChange={(e) => setConfirm(e.target.value)}
              autoComplete="off"
            />
          </Field>
          <MutationError error={remove.error} />
          <button
            type="button"
            className={`${btn} border-bad text-bad`}
            disabled={confirm !== info.name || remove.isPending}
            onClick={() => remove.mutate()}
          >
            {remove.isPending ? 'Deleting…' : 'Delete this repository'}
          </button>
        </div>
      </Box>
    </div>
  )
}
