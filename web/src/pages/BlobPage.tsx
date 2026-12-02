import { Link } from 'react-router-dom'
import { useQuery } from '@tanstack/react-query'
import { FileText, History, Lock, Users } from 'lucide-react'
import { api, pathAccess, rawUrl } from '../lib/api'
import { baseName, formatBytes } from '../lib/format'
import { blameUrl, commitsUrl } from '../lib/refs'
import { CodeView } from '../components/CodeView'
import { Breadcrumb, LatestCommit, useRefPath, useSwitchRef } from '../components/codeParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Box, btn, Empty, ErrorBox, Spinner } from '../components/ui'

const MAX_VIEW_BYTES = 2 * 1024 * 1024

function isBinary(bytes: ArrayBuffer): boolean {
  const view = new Uint8Array(bytes, 0, Math.min(bytes.byteLength, 8000))
  return view.includes(0)
}

export default function BlobPage() {
  const { key, info, refs } = useRepoCtx()
  const { ref, path, ready } = useRefPath()
  const switchRef = useSwitchRef('blob')
  const file = useQuery({
    queryKey: ['content', key, ref, path],
    queryFn: () => api.content(key, path, ref),
    enabled: ready && !!path,
  })

  // Effective protected-path rules; a failure (older server) simply shows no lock.
  const rules = useQuery({
    queryKey: ['effective-paths', key],
    queryFn: () => api.effectivePathRules(key),
    retry: false,
    staleTime: 60_000,
  })
  const locked = !!path && pathAccess(rules.data, path) === 'read'

  let body
  const bytes = file.data?.bytes
  if (!ready || file.isPending) body = <Spinner />
  else if (file.isError) body = <ErrorBox error={file.error} />
  else if (bytes && isBinary(bytes)) body = <Empty>Binary file ({formatBytes(bytes.byteLength)}) cannot be displayed.</Empty>
  else if (bytes && bytes.byteLength > MAX_VIEW_BYTES) body = <Empty>File is too large to display ({formatBytes(bytes.byteLength)}).</Empty>
  else if (bytes && bytes.byteLength === 0) body = <Empty>This file is empty.</Empty>
  else if (bytes) body = <CodeView text={new TextDecoder().decode(bytes)} path={path} />

  const openRaw = () => {
    if (!bytes) return
    const url = URL.createObjectURL(new Blob([bytes], { type: 'text/plain;charset=utf-8' }))
    window.open(url, '_blank', 'noopener')
    setTimeout(() => URL.revokeObjectURL(url), 60_000)
  }
  const lineCount = bytes && !isBinary(bytes) ? new TextDecoder().decode(bytes).split('\n').length - (new TextDecoder().decode(bytes).endsWith('\n') ? 1 : 0) : null

  return (
    <div>
      <div className="mb-3 flex flex-wrap items-center gap-3">
        <RefSelector refs={refs} current={ref} onSelect={(r) => switchRef(r, path)} />
        <Breadcrumb repo={key} name={info.name} refName={ref} path={path} isFile />
      </div>
      <Box>
        <LatestCommit repo={key} refName={ref} path={path} />
        <div className="flex flex-wrap items-center gap-2 border-b border-line bg-subtle px-3 py-1.5 text-xs text-muted">
          <FileText className="h-4 w-4" aria-hidden />
          <span className="font-medium text-fg">{baseName(path)}</span>
          {lineCount !== null && <span>{lineCount} lines</span>}
          {bytes && <span>· {formatBytes(bytes.byteLength)}</span>}
          {locked && (
            <span className="flex items-center gap-1 text-warn" title="This path is protected by a path rule">
              <Lock className="h-3.5 w-3.5" aria-hidden />
              You can&apos;t change this file
            </span>
          )}
          <span className="flex-1" />
          <button type="button" className={btn} onClick={openRaw} disabled={!bytes}>
            Raw
          </button>
          <a className={`${btn} hover:no-underline`} href={rawUrl(key, path, ref)} download={baseName(path)}>
            Download
          </a>
          <Link className={`${btn} hover:no-underline`} to={blameUrl(key, ref, path)}>
            <Users className="h-3.5 w-3.5" aria-hidden />
            Blame
          </Link>
          <Link className={`${btn} hover:no-underline`} to={commitsUrl(key, ref, path)}>
            <History className="h-3.5 w-3.5" aria-hidden />
            History
          </Link>
        </div>
        {body}
      </Box>
    </div>
  )
}
