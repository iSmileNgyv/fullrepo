'use client'

import { useState } from 'react'
import type { FormEvent } from 'react'
import * as Dialog from '@radix-ui/react-dialog'
import { toast } from 'sonner'
import { useRouter } from 'next/navigation'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { X } from 'lucide-react'
import { api } from '../lib/api'
import { ErrorBox, input } from '../components/ui'

export function NewRepositoryDialog({ onClose }: { onClose: () => void }) {
  const { push: navigate } = useRouter()
  const client = useQueryClient()
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [privateRepo, setPrivateRepo] = useState(true)
  const create = useMutation({
    mutationFn: () =>
      api.createRepository({
        name: name.trim(),
        description: description.trim() || undefined,
        privateRepo,
      }),
    onSuccess: (repo) => {
      toast.success('Repository created')
      onClose()
      void client.invalidateQueries({ queryKey: ['repositories'] })
      navigate(`/${encodeURIComponent(repo.key)}`)
    },
  })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    create.mutate()
  }
  return (
    <Dialog.Root open onOpenChange={(open) => { if (!open) onClose() }}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="form-dialog">
          <form onSubmit={submit} className="p-5">
            <div className="mb-3 flex items-center justify-between">
              <Dialog.Title className="text-base font-semibold">New repository</Dialog.Title>
              <Dialog.Description className="sr-only">Set the repository name and visibility.</Dialog.Description>
          <button type="button" onClick={onClose} className="rounded p-1 hover:bg-inset" aria-label="Close">
            <X className="h-4 w-4" />
          </button>
        </div>
        <label className="mb-3 block text-sm">
          <span className="mb-1 block font-medium">Name</span>
          <input
            className={input}
            value={name}
            onChange={(e) => setName(e.target.value)}
            required
            minLength={3}
            maxLength={100}
            pattern="[a-zA-Z0-9_\-]+"
            title="3-100 characters: letters, digits, - and _"
            autoFocus
          />
        </label>
        <label className="mb-3 block text-sm">
          <span className="mb-1 block font-medium">Description (optional)</span>
          <input
            className={input}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            maxLength={500}
          />
        </label>
        <fieldset className="mb-4 text-sm">
          <legend className="mb-1 font-medium">Visibility</legend>
          <label className="mr-4 inline-flex items-center gap-1.5">
            <input type="radio" checked={privateRepo} onChange={() => setPrivateRepo(true)} /> Private
          </label>
          <label className="inline-flex items-center gap-1.5">
            <input type="radio" checked={!privateRepo} onChange={() => setPrivateRepo(false)} /> Public
          </label>
        </fieldset>
        {create.isError && <ErrorBox error={create.error} />}
        <div className="flex justify-end gap-2">
          <button type="button" className="button" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="button button--primary" disabled={create.isPending}>
            Create repository
          </button>
        </div>
      </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  )
}
