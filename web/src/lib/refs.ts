import type { Refs } from './api'

export interface RefAndPath {
  ref: string
  path: string
}

/**
 * URLs look like `/repo/tree/<ref>/<path>`. Branch names may contain slashes, so
 * the ref is the longest known branch/tag that prefixes the remainder; if none
 * matches, the first segment is used (commit ids, unknown refs).
 */
export function splitRef(rest: string, refs: Refs | undefined): RefAndPath {
  const clean = rest.replace(/^\/+|\/+$/g, '')
  if (!clean) return { ref: '', path: '' }
  const names = [...Object.keys(refs?.branches ?? {}), ...Object.keys(refs?.tags ?? {})]
  let best = ''
  for (const name of names) {
    if ((clean === name || clean.startsWith(name + '/')) && name.length > best.length) {
      best = name
    }
  }
  if (!best) best = clean.split('/')[0]
  return { ref: best, path: clean.slice(best.length).replace(/^\/+/, '') }
}

export function enc(path: string): string {
  return path.split('/').map(encodeURIComponent).join('/')
}

export const repoPath = (repo: string) => `/${encodeURIComponent(repo)}`

/** Keys that are also top-level pages (the server refuses them for new repositories since 0.5.0). An older
 *  repository with such a key keeps every page except its overview URL, so links open its code instead. */
export const PAGE_KEYS = new Set(['api', 'auth', 'mcp', 'runner', 'healthz', 'login', 'connect', 'devices', 'workspaces', 'executions', 'tasks', 'checkpoints', 'downloads', 'settings'])

/** Where a link to a repository goes. */
export const repoHome = (repo: string) => PAGE_KEYS.has(repo) ? `${repoPath(repo)}/tree` : repoPath(repo)

export function findingsUrl(repo: string, id?: number): string {
  const base = `${repoPath(repo)}/findings`
  return id === undefined ? base : `${base}/${id}`
}

export const isTaskRef = (value: string) => /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/.test(value)

export function tasksUrl(repo: string, taskRef?: string): string {
  const base = `${repoPath(repo)}/tasks`
  return taskRef === undefined ? base : `${base}/${encodeURIComponent(taskRef)}`
}

export function treeUrl(repo: string, ref: string, path = ''): string {
  return `${repoPath(repo)}/tree/${enc(ref)}${path ? '/' + enc(path) : ''}`
}
export function blobUrl(repo: string, ref: string, path: string): string {
  return `${repoPath(repo)}/blob/${enc(ref)}/${enc(path)}`
}
export function blameUrl(repo: string, ref: string, path: string): string {
  return `${repoPath(repo)}/blame/${enc(ref)}/${enc(path)}`
}
export function commitsUrl(repo: string, ref: string, path = ''): string {
  return `${repoPath(repo)}/commits/${enc(ref)}${path ? '/' + enc(path) : ''}`
}
export function commitUrl(repo: string, id: string): string {
  return `${repoPath(repo)}/commit/${encodeURIComponent(id)}`
}
export function compareUrl(repo: string, base: string, head: string): string {
  return `${repoPath(repo)}/compare/${enc(base)}...${enc(head)}`
}

export function pullsUrl(repo: string, id?: number | 'new'): string {
  const base = `${repoPath(repo)}/pulls`
  return id === undefined ? base : `${base}/${id}`
}

export function docsUrl(repo: string, id?: number | 'context' | 'new', query = ''): string {
  const base = `${repoPath(repo)}/docs`
  return `${id === undefined ? base : `${base}/${id}`}${query}`
}

export interface SearchUrlOpts {
  type?: string
  ref?: string
  mode?: string
  case?: boolean
  exact?: boolean
  path?: string
  branch?: string
}
export function searchUrl(repo: string, q: string, o: SearchUrlOpts = {}): string {
  const p = new URLSearchParams()
  if (q) p.set('q', q)
  if (o.type && o.type !== 'all') p.set('type', o.type)
  if (o.ref) p.set('ref', o.ref)
  if (o.mode === 'regex') p.set('mode', 'regex')
  if (o.case) p.set('case', 'true')
  if (o.exact) p.set('exact', 'true')
  if (o.path) p.set('path', o.path)
  if (o.branch) p.set('branch', o.branch)
  const s = p.toString()
  return `${repoPath(repo)}/search${s ? `?${s}` : ''}`
}
