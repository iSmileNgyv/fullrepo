'use client'

import Link from 'next/link'
import { useQuery } from '@tanstack/react-query'
import { api } from '../lib/api'
import { firstLine, shortId, timeAgo } from '../lib/format'
import { blobUrl, commitUrl } from '../lib/refs'
import { TokenLine, useHighlighted } from '../components/CodeView'
import { Breadcrumb, useRefPath, useSwitchRef } from '../components/codeParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Box, btn, Empty, ErrorBox, Spinner } from '../components/ui'

function BlameTable({ repo, text, path, lines }: { repo: string; text: string; path: string; lines: { commitId: string; commitMessage: string | null; timestamp: string | null }[] }) {
  const tokens = useHighlighted(text, path)
  return (
    <div className="overflow-x-auto">
      <table className="code">
        <tbody>
          {lines.map((l, i) => {
            const first = i === 0 || lines[i - 1].commitId !== l.commitId
            return (
              <tr key={i} id={`L${i + 1}`} className={first && i > 0 ? 'border-t border-line' : ''}>
                <td className="w-[1%] whitespace-nowrap px-2 align-top font-sans text-xs sm:w-72 sm:min-w-72 sm:max-w-72">
                  {first && (
                    <div className="flex items-center gap-2">
                      <Link href={commitUrl(repo, l.commitId)} className="font-mono">
                        {shortId(l.commitId)}
                      </Link>
                      <span className="hidden min-w-0 flex-1 truncate text-muted sm:inline" title={l.commitMessage ?? ''}>
                        {firstLine(l.commitMessage)}
                      </span>
                      <span className="hidden text-muted md:inline">{timeAgo(l.timestamp)}</span>
                    </div>
                  )}
                </td>
                <td className="ln">
                  <a href={`#L${i + 1}`} className="text-muted hover:no-underline">
                    {i + 1}
                  </a>
                </td>
                <td className="src">{tokens[i] && <TokenLine tokens={tokens[i]} />}</td>
              </tr>
            )
          })}
        </tbody>
      </table>
    </div>
  )
}

export default function BlamePage() {
  const { key, info, refs } = useRepoCtx()
  const { ref, path, ready } = useRefPath()
  const switchRef = useSwitchRef('blob')
  const blame = useQuery({
    queryKey: ['blame', key, ref, path],
    queryFn: () => api.blame(key, path, ref),
    enabled: ready && !!path,
  })
  const b = blame.data
  const lines = b ? b.lines.filter((l, i, all) => !(i === all.length - 1 && l.content === '' && all.length > 1)) : []
  const text = lines.map((l) => l.content).join('\n')

  return (
    <div>
      <h1 className="sr-only">Blame of {path}</h1>
      <div className="mb-3 flex flex-wrap items-center gap-3">
        <RefSelector refs={refs} current={ref} onSelect={(r) => switchRef(r, path)} />
        <Breadcrumb repo={key} name={info.name} refName={ref} path={path} isFile />
      </div>
      <Box
        title="Blame"
        right={
          <Link href={blobUrl(key, ref, path)} className={`${btn} hover:no-underline`}>
            Normal view
          </Link>
        }
      >
        {!ready || blame.isPending ? (
          <Spinner />
        ) : blame.isError ? (
          <ErrorBox error={blame.error} />
        ) : b?.binary ? (
          <Empty>Binary file.</Empty>
        ) : (
          <BlameTable repo={key} text={text} path={path} lines={lines} />
        )}
      </Box>
    </div>
  )
}
