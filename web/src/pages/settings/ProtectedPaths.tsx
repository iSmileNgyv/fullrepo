import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ChevronLeft, File as FileIcon, Folder, FolderOpen, Lock, Pencil, Trash2 } from 'lucide-react'
import { api } from '../../lib/api'
import type { PathAccess, PathRuleInput } from '../../lib/api'
import { useRepoCtx } from '../../components/RepoLayout'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../../components/ui'
import { Field, MutationError, PageTitle } from './shared'

type Who = 'everyone' | 'user' | 'token'

/** Lets the user pick a file or folder from the repository tree. */
function PathPicker({ repo, branch, onPick }: { repo: string; branch: string; onPick: (path: string) => void }) {
  const [dir, setDir] = useState('')
  const q = useQuery({ queryKey: ['tree', repo, branch, dir], queryFn: () => api.tree(repo, branch, dir) })
  const parent = dir.includes('/') ? dir.slice(0, dir.lastIndexOf('/')) : ''
  return (
    <div className="rounded-md border border-line">
      <div className="flex items-center gap-2 border-b border-line bg-subtle px-2 py-1 text-xs">
        {dir && (
          <button type="button" className="rounded p-0.5 hover:bg-inset" aria-label="Up one level" onClick={() => setDir(parent)}>
            <ChevronLeft className="h-4 w-4" />
          </button>
        )}
        <FolderOpen className="h-3.5 w-3.5 text-muted" aria-hidden />
        <span className="font-mono">/{dir}</span>
        <span className="flex-1" />
        <button type="button" className={btn} onClick={() => onPick(dir ? `${dir}/` : '/')}>
          Use this folder
        </button>
      </div>
      <div className="max-h-56 overflow-auto">
        {q.isPending ? (
          <Spinner />
        ) : q.isError ? (
          <ErrorBox error={q.error} />
        ) : q.data.entries.length === 0 ? (
          <Empty>Empty folder.</Empty>
        ) : (
          <ul>
            {q.data.entries.map((e) => (
              <li key={e.path} className="flex items-center gap-2 border-b border-line px-2 py-1 text-sm last:border-b-0">
                {e.type === 'DIR' ? (
                  <button type="button" className="flex flex-1 items-center gap-2 text-left" onClick={() => setDir(e.path)}>
                    <Folder className="h-4 w-4 text-accent" aria-hidden />
                    {e.name}
                  </button>
                ) : (
                  <span className="flex flex-1 items-center gap-2">
                    <FileIcon className="h-4 w-4 text-muted" aria-hidden />
                    {e.name}
                  </span>
                )}
                <button type="button" className="text-xs text-accent hover:underline" onClick={() => onPick(e.type === 'DIR' ? `${e.path}/` : e.path)}>
                  Select
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  )
}

export default function ProtectedPaths() {
  const { key, info } = useRepoCtx()
  const qc = useQueryClient()
  const rules = useQuery({ queryKey: ['pathrules', key], queryFn: () => api.pathRules(key) })
  const [who, setWho] = useState<Who>('everyone')
  const [email, setEmail] = useState('')
  const [tokenId, setTokenId] = useState('')
  const [path, setPath] = useState('')
  const [access, setAccess] = useState<PathAccess>('read')
  const [picking, setPicking] = useState(false)

  const add = useMutation({
    mutationFn: () => {
      const body: PathRuleInput = { path: path.trim(), access }
      if (who === 'user') body.email = email.trim()
      if (who === 'token') body.tokenId = Number(tokenId)
      return api.createPathRule(key, body)
    },
    onSuccess: () => {
      setPath('')
      void qc.invalidateQueries({ queryKey: ['pathrules', key] })
      void qc.invalidateQueries({ queryKey: ['effective-paths', key] })
    },
  })
  const remove = useMutation({
    mutationFn: (id: number) => api.deletePathRule(key, id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['pathrules', key] })
      void qc.invalidateQueries({ queryKey: ['effective-paths', key] })
    },
  })

  const valid =
    path.trim() !== '' &&
    (who === 'everyone' || (who === 'user' && email.trim() !== '') || (who === 'token' && Number(tokenId) > 0))

  return (
    <div className="space-y-6">
      <div>
        <PageTitle title="Protected paths">
          Files and folders that cannot be changed. Reading is never restricted. Without a matching rule the
          member&apos;s normal repository permission applies; the longest matching path wins, and a rule can only
          reduce access, never grant more.
        </PageTitle>
        <Box title="Add a rule">
          <form
            className="space-y-4 p-4"
            onSubmit={(e) => {
              e.preventDefault()
              add.mutate()
            }}
          >
            <div className="grid gap-3 md:grid-cols-2">
              <Field label="Applies to">
                <select className={input} value={who} onChange={(e) => setWho(e.target.value as Who)}>
                  <option value="everyone">Everyone with access</option>
                  <option value="user">A specific user</option>
                  <option value="token">A specific access token</option>
                </select>
              </Field>
              {who === 'user' && (
                <Field label="User email">
                  <input className={input} type="email" value={email} onChange={(e) => setEmail(e.target.value)} placeholder="name@example.com" />
                </Field>
              )}
              {who === 'token' && (
                <Field label="Token id" hint="The numeric id of a personal access token, e.g. one given to an AI task.">
                  <input className={input} type="number" min={1} value={tokenId} onChange={(e) => setTokenId(e.target.value)} />
                </Field>
              )}
              <Field label="Access" hint={access === 'read' ? 'Cannot be added, changed, deleted or moved.' : 'May be changed (useful as an exception inside a read-only folder).'}>
                <select className={input} value={access} onChange={(e) => setAccess(e.target.value as PathAccess)}>
                  <option value="read">Read only</option>
                  <option value="write">Write</option>
                </select>
              </Field>
            </div>
            <Field label="Path" hint="A folder ends with / (infra/), a file does not (config/prod.yml), / means everything.">
              <div className="flex gap-2">
                <input className={`${input} font-mono`} value={path} onChange={(e) => setPath(e.target.value)} placeholder="infra/" />
                <button type="button" className={btn} onClick={() => setPicking(!picking)}>
                  {picking ? 'Close picker' : 'Pick from tree'}
                </button>
              </div>
            </Field>
            {picking && (
              <PathPicker
                repo={key}
                branch={info.defaultBranch}
                onPick={(p) => {
                  setPath(p)
                  setPicking(false)
                }}
              />
            )}
            <MutationError error={add.error} />
            <button type="submit" className={btnPrimary} disabled={!valid || add.isPending}>
              {add.isPending ? 'Adding…' : 'Add rule'}
            </button>
          </form>
        </Box>
      </div>

      {rules.isPending ? (
        <Spinner />
      ) : rules.isError ? (
        <ErrorBox error={rules.error} />
      ) : rules.data.rules.length === 0 ? (
        <Box>
          <Empty>No protected paths. Everyone may change everything their repository permission allows.</Empty>
        </Box>
      ) : (
        <Box title="Rules">
          <table className="w-full text-sm">
            <thead className="border-b border-line bg-subtle text-left text-xs text-muted">
              <tr>
                <th className="px-3 py-1.5 font-medium">Path</th>
                <th className="px-3 py-1.5 font-medium">Applies to</th>
                <th className="px-3 py-1.5 font-medium">Access</th>
                <th className="px-3 py-1.5" />
              </tr>
            </thead>
            <tbody>
              {rules.data.rules.map((r) => (
                <tr key={r.id} className="border-b border-line last:border-b-0">
                  <td className="px-3 py-2 font-mono">{r.path}</td>
                  <td className="px-3 py-2">
                    {r.tokenId !== null
                      ? `Token ${r.tokenName ?? `#${r.tokenId}`}`
                      : (r.userEmail ?? r.userUid ?? 'Everyone')}
                  </td>
                  <td className="px-3 py-2">
                    {r.access === 'read' ? (
                      <Badge tone="warn">
                        <Lock className="mr-1 h-3 w-3" aria-hidden />
                        Read only
                      </Badge>
                    ) : (
                      <Badge tone="good">
                        <Pencil className="mr-1 h-3 w-3" aria-hidden />
                        Write
                      </Badge>
                    )}
                  </td>
                  <td className="px-3 py-2 text-right">
                    <button
                      type="button"
                      className={btn}
                      disabled={remove.isPending}
                      aria-label={`Delete rule for ${r.path}`}
                      onClick={() => remove.mutate(r.id)}
                    >
                      <Trash2 className="h-3.5 w-3.5" aria-hidden />
                      Delete
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <MutationError error={remove.error} />
        </Box>
      )}
    </div>
  )
}
