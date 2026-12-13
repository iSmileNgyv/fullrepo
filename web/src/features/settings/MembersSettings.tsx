'use client'

import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ChevronDown, ChevronRight, Trash2 } from 'lucide-react'
import { api } from '../../lib/api'
import type { Member, Permissions } from '../../lib/api'
import { useRepoCtx } from '../../components/RepoLayout'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../../components/ui'
import { Check, MutationError, PageTitle } from './shared'

const FLAGS: { key: keyof Permissions; label: string }[] = [
  { key: 'canRead', label: 'Read' },
  { key: 'canPull', label: 'Pull' },
  { key: 'canPush', label: 'Push' },
  { key: 'canCreateBranch', label: 'Create branch' },
  { key: 'canDeleteBranch', label: 'Delete branch' },
  { key: 'canMerge', label: 'Merge' },
  { key: 'canCreateTag', label: 'Create tag' },
  { key: 'canDeleteTag', label: 'Delete tag' },
  { key: 'canManageRepo', label: 'Manage repository' },
  { key: 'canBypassTaskPolicy', label: 'Bypass task policy' },
]

const NONE: Permissions = {
  canRead: false,
  canPull: false,
  canPush: false,
  canCreateBranch: false,
  canDeleteBranch: false,
  canMerge: false,
  canCreateTag: false,
  canDeleteTag: false,
  canManageRepo: false,
  canBypassTaskPolicy: false,
}

export type Role = 'read' | 'write' | 'maintain' | 'admin'

const READ: Permissions = { ...NONE, canRead: true, canPull: true }
const WRITE: Permissions = { ...READ, canPush: true, canCreateBranch: true, canCreateTag: true }
const MAINTAIN: Permissions = {
  ...WRITE,
  canDeleteBranch: true,
  canDeleteTag: true,
  canMerge: true,
}
const ADMIN: Permissions = { ...MAINTAIN, canManageRepo: true, canBypassTaskPolicy: true }

export const ROLES: Record<Role, { label: string; hint: string; permissions: Permissions }> = {
  read: { label: 'Read', hint: 'View and pull', permissions: READ },
  write: { label: 'Write', hint: 'Push, create branches and tags', permissions: WRITE },
  maintain: { label: 'Maintain', hint: 'Write + merge, delete branches and tags', permissions: MAINTAIN },
  admin: { label: 'Admin', hint: 'Everything, including settings', permissions: ADMIN },
}

const same = (a: Permissions, b: Permissions) => FLAGS.every(({ key }) => a[key] === b[key])

/** The preset that exactly matches `p`, or null for a custom combination. */
export function roleOf(p: Permissions): Role | null {
  for (const role of Object.keys(ROLES) as Role[]) {
    if (same(p, ROLES[role].permissions)) return role
  }
  return null
}

function pick(member: Member): Permissions {
  return Object.fromEntries(FLAGS.map(({ key }) => [key, member[key]])) as unknown as Permissions
}

function MemberRow({ repo, member }: { repo: string; member: Member }) {
  const qc = useQueryClient()
  const [open, setOpen] = useState(false)
  const [draft, setDraft] = useState<Permissions>(pick(member))
  const refresh = () => qc.invalidateQueries({ queryKey: ['members', repo] })
  const save = useMutation({
    mutationFn: (p: Permissions) => api.setMember(repo, member.userEmail, p),
    onSuccess: refresh,
  })
  const remove = useMutation({
    mutationFn: () => api.removeMember(repo, member.userEmail),
    onSuccess: refresh,
  })
  const current = pick(member)
  const role = roleOf(current)
  return (
    <li className="border-b border-line last:border-b-0">
      <div className="flex flex-wrap items-center gap-3 px-3 py-2">
        <button
          type="button"
          className="rounded p-1 text-muted hover:bg-inset"
          aria-label={open ? 'Hide advanced permissions' : 'Show advanced permissions'}
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          {open ? <ChevronDown className="h-4 w-4" /> : <ChevronRight className="h-4 w-4" />}
        </button>
        <div className="min-w-0 flex-1">
          <div className="truncate font-medium">{member.userEmail}</div>
          <div className="flex gap-2 text-xs text-muted">
            {member.owner && <Badge tone="accent">Owner</Badge>}
            {member.pending && <Badge tone="warn">Invited - not signed in yet</Badge>}
            {!role && !member.owner && <Badge>Custom</Badge>}
          </div>
        </div>
        {member.owner ? (
          <span className="text-sm text-muted">Full access</span>
        ) : (
          <>
            <select
              className={`${input} !w-auto max-w-full`}
              aria-label={`Role of ${member.userEmail}`}
              value={role ?? 'custom'}
              disabled={save.isPending}
              onChange={(e) => {
                const next = e.target.value as Role
                setDraft(ROLES[next].permissions)
                save.mutate(ROLES[next].permissions)
              }}
            >
              {!role && <option value="custom">Custom</option>}
              {(Object.keys(ROLES) as Role[]).map((r) => (
                <option key={r} value={r}>
                  {ROLES[r].label}
                </option>
              ))}
            </select>
            <button
              type="button"
              className={btn}
              disabled={remove.isPending}
              onClick={() => {
                if (window.confirm(`Remove ${member.userEmail} from this repository?`)) remove.mutate()
              }}
            >
              <Trash2 className="h-3.5 w-3.5" aria-hidden />
              Remove
            </button>
          </>
        )}
      </div>
      {open && (
        <div className="border-t border-line bg-subtle px-3 py-3">
          <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
            {FLAGS.map(({ key, label }) => (
              <Check
                key={key}
                checked={member.owner ? true : draft[key]}
                disabled={member.owner}
                onChange={(v) => setDraft({ ...draft, [key]: v })}
              >
                {label}
              </Check>
            ))}
          </div>
          {!member.owner && (
            <div className="mt-3">
              <button
                type="button"
                className={btnPrimary}
                disabled={save.isPending || same(draft, current)}
                onClick={() => save.mutate(draft)}
              >
                Save permissions
              </button>
            </div>
          )}
        </div>
      )}
      <div className="px-3">
        <MutationError error={save.error ?? remove.error} />
      </div>
    </li>
  )
}

export default function MembersSettings() {
  const { key } = useRepoCtx()
  const qc = useQueryClient()
  const q = useQuery({ queryKey: ['members', key], queryFn: () => api.members(key) })
  const [email, setEmail] = useState('')
  const [role, setRole] = useState<Role>('write')
  const [advanced, setAdvanced] = useState(false)
  const [custom, setCustom] = useState<Permissions>(WRITE)
  const add = useMutation({
    mutationFn: () => api.setMember(key, email.trim(), advanced ? custom : ROLES[role].permissions),
    onSuccess: () => {
      setEmail('')
      void qc.invalidateQueries({ queryKey: ['members', key] })
    },
  })

  return (
    <div className="space-y-6">
      <div>
        <PageTitle title="Members">
          People who can access this repository. Someone who has not signed in yet is invited by email and gets
          access on their first login.
        </PageTitle>
        <Box title="Add a member">
          <form
            className="space-y-3 p-4"
            onSubmit={(e) => {
              e.preventDefault()
              add.mutate()
            }}
          >
            <div className="flex flex-wrap gap-2">
              <input
                className={`${input} min-w-64 flex-1`}
                type="email"
                placeholder="name@example.com"
                aria-label="Email address"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                required
              />
              <select
                className={`${input} !w-auto max-w-full`}
                aria-label="Role"
                value={role}
                disabled={advanced}
                onChange={(e) => {
                  const next = e.target.value as Role
                  setRole(next)
                  setCustom(ROLES[next].permissions)
                }}
              >
                {(Object.keys(ROLES) as Role[]).map((r) => (
                  <option key={r} value={r}>
                    {ROLES[r].label} - {ROLES[r].hint}
                  </option>
                ))}
              </select>
              <button type="submit" className={btnPrimary} disabled={add.isPending || !email.trim()}>
                {add.isPending ? 'Adding…' : 'Add member'}
              </button>
            </div>
            <Check checked={advanced} onChange={setAdvanced}>
              Advanced: choose individual permissions
            </Check>
            {advanced && (
              <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
                {FLAGS.map(({ key: flag, label }) => (
                  <Check key={flag} checked={custom[flag]} onChange={(v) => setCustom({ ...custom, [flag]: v })}>
                    {label}
                  </Check>
                ))}
              </div>
            )}
            <MutationError error={add.error} />
          </form>
        </Box>
      </div>
      {q.isPending ? (
        <Spinner />
      ) : q.isError ? (
        <ErrorBox error={q.error} />
      ) : q.data.length === 0 ? (
        <Box>
          <Empty>No members.</Empty>
        </Box>
      ) : (
        <Box title={`${q.data.length} ${q.data.length === 1 ? 'member' : 'members'}`}>
          <ul>
            {q.data.map((m) => (
              <MemberRow
                key={`${m.userEmail}:${m.pending ? 'p' : ''}:${FLAGS.map((f) => (m[f.key] ? 1 : 0)).join('')}`}
                repo={key}
                member={m}
              />
            ))}
          </ul>
        </Box>
      )}
    </div>
  )
}
