import { lazy, Suspense } from 'react'
import { Link } from 'react-router-dom'
import { useQuery } from '@tanstack/react-query'
import { BookOpen, File as FileIcon, Folder } from 'lucide-react'
import { api } from '../lib/api'
import type { TreeEntry } from '../lib/api'
import { baseName, firstLine, timeAgo } from '../lib/format'
import { blobUrl, treeUrl } from '../lib/refs'
import { Breadcrumb, LatestCommit, useRefPath, useSwitchRef } from '../components/codeParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Box, CopyButton, Empty, ErrorBox, Spinner } from '../components/ui'

const Markdown = lazy(() => import('../components/Markdown'))

const MAX_LAST_COMMIT_LOOKUPS = 25

function LastCommitCell({ repo, refName, entry, enabled }: { repo: string; refName: string; entry: TreeEntry; enabled: boolean }) {
  const q = useQuery({
    queryKey: ['lastcommit', repo, refName, entry.path],
    queryFn: () => api.history(repo, entry.path, refName, 1),
    enabled: enabled && entry.type === 'FILE',
    staleTime: 5 * 60_000,
    retry: false,
  })
  const c = q.data?.commits[0]
  if (!c) return <td className="hidden sm:table-cell" colSpan={2} />
  return (
    <>
      <td className="hidden max-w-0 truncate px-3 text-muted sm:table-cell">
        <Link to={`/${encodeURIComponent(repo)}/commit/${encodeURIComponent(c.commitId)}`} className="text-muted">
          {firstLine(c.message)}
        </Link>
      </td>
      <td className="hidden whitespace-nowrap px-3 text-right text-muted sm:table-cell">{timeAgo(c.timestamp)}</td>
    </>
  )
}

function Readme({ repo, refName, entries }: { repo: string; refName: string; entries: TreeEntry[] }) {
  const readme = entries.find((e) => e.type === 'FILE' && /^readme(\.(md|markdown))?$/i.test(e.name))
  const q = useQuery({
    queryKey: ['readme', repo, refName, readme?.path, readme?.blobHash],
    queryFn: async () => new TextDecoder().decode((await api.content(repo, readme!.path, refName)).bytes),
    enabled: !!readme,
  })
  if (!readme) return null
  const isMd = /\.(md|markdown)$/i.test(readme.name)
  return (
    <Box
      className="mt-4"
      title={
        <span className="flex items-center gap-2">
          <BookOpen className="h-4 w-4" aria-hidden />
          {readme.name}
        </span>
      }
    >
      <div className="p-4">
        {q.isPending ? (
          <Spinner />
        ) : q.isError ? (
          <ErrorBox error={q.error} />
        ) : isMd ? (
          <Suspense fallback={<Spinner />}>
            <Markdown text={q.data} />
          </Suspense>
        ) : (
          <pre className="whitespace-pre-wrap font-mono text-sm">{q.data}</pre>
        )}
      </div>
    </Box>
  )
}

/** Shown instead of the tree while the repository has no branches yet. */
function EmptyRepo({ repo }: { repo: string }) {
  const server = window.location.origin
  const steps = [
    `fr login ${server}`,
    'cd <your-project>',
    'fr init',
    `fr remote-config --url ${server} --repo ${repo}`,
    'fr add -A',
    'fr commit -m "Initial commit"',
    'fr push',
  ].join('\n')
  return (
    <Box title="Quick setup">
      <div className="space-y-3 p-4 text-sm">
        <p className="text-muted">This repository is empty. Push an existing project from the command line:</p>
        <div className="relative">
          <pre className="overflow-x-auto rounded-md border border-line bg-subtle p-3 font-mono text-xs">{steps}</pre>
          <div className="absolute right-2 top-2">
            <CopyButton text={steps} />
          </div>
        </div>
        <p className="text-muted">
          Exclude files with a <code className="font-mono">.fullrepoignore</code> (gitignore syntax).{' '}
          <code className="font-mono">.git/</code> and <code className="font-mono">.fullrepo/</code> are never uploaded.
        </p>
      </div>
    </Box>
  )
}

export default function TreePage() {
  const { key, info, refs, refsLoading } = useRepoCtx()
  const { ref, path, ready } = useRefPath()
  const switchRef = useSwitchRef('tree')
  const empty = !refsLoading && !!refs && Object.keys(refs.branches).length === 0
  const tree = useQuery({
    queryKey: ['tree', key, ref, path],
    queryFn: () => api.tree(key, ref, path),
    enabled: ready && !empty,
  })

  if (empty) return <EmptyRepo repo={key} />

  return (
    <div>
      <div className="mb-3 flex flex-wrap items-center gap-3">
        <RefSelector refs={refs} current={ref} onSelect={(r) => switchRef(r, path)} />
        <Breadcrumb repo={key} name={info.name} refName={ref} path={path} />
      </div>
      <Box>
        <LatestCommit repo={key} refName={ref} path={path} />
        {!ready || tree.isPending ? (
          <Spinner />
        ) : tree.isError ? (
          <ErrorBox error={tree.error} />
        ) : tree.data.entries.length === 0 ? (
          <Empty>{path ? 'This directory is empty or does not exist.' : 'This repository is empty.'}</Empty>
        ) : (
          <table className="w-full table-fixed text-sm">
            <tbody className="divide-y divide-line">
              {path && (
                <tr className="hover:bg-subtle">
                  <td className="px-3 py-1.5" colSpan={3}>
                    <Link to={treeUrl(key, ref, path.split('/').slice(0, -1).join('/'))} className="flex items-center gap-2" title="Parent directory">
                      <Folder className="h-4 w-4 shrink-0 text-accent" aria-hidden />
                      ..
                    </Link>
                  </td>
                </tr>
              )}
              {tree.data.entries.map((e, i) => (
                <tr key={e.path} className="hover:bg-subtle">
                  <td className="w-[45%] px-3 py-1.5 sm:w-[30%]">
                    <Link
                      to={e.type === 'DIR' ? treeUrl(key, ref, e.path) : blobUrl(key, ref, e.path)}
                      className="flex items-center gap-2 text-fg"
                    >
                      {e.type === 'DIR' ? (
                        <Folder className="h-4 w-4 shrink-0 text-accent" aria-hidden />
                      ) : (
                        <FileIcon className="h-4 w-4 shrink-0 text-muted" aria-hidden />
                      )}
                      <span className="truncate">{baseName(e.name)}</span>
                    </Link>
                  </td>
                  <LastCommitCell repo={key} refName={ref} entry={e} enabled={i < MAX_LAST_COMMIT_LOOKUPS} />
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Box>
      {tree.data && <Readme repo={key} refName={ref} entries={tree.data.entries} />}
    </div>
  )
}
