'use client'

import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ChevronRight, FolderOpen } from 'lucide-react'
import { api, ApiError } from '../../lib/api'
import { FileGlyph } from '../../components/FileGlyph'
import { CopyButton, Skeleton } from '../../components/ui'
import { Collapsible, bytes } from '../../components/runtimeParts'

const isDir = (type: string) => type === 'dir' || type === 'directory'

/** Files as they are now in the workspace on the device: read-only browsing, one folder at a time. */
export function WorkspaceFiles({ repo, id, ready }: { repo: string; id: string; ready: boolean }) {
  const [folder, setFolder] = useState('')
  const [file, setFile] = useState<string | null>(null)
  const tree = useQuery({ queryKey: ['workspace-tree', repo, id, folder], queryFn: () => api.workspaceTree(repo, id, folder), enabled: ready, retry: false })
  const content = useQuery({ queryKey: ['workspace-file', repo, id, file], queryFn: () => api.workspaceFile(repo, id, file!), enabled: ready && file !== null, retry: false })
  const parts = folder ? folder.split('/') : []
  const entries = [...(tree.data?.entries ?? [])].filter((entry) => !entry.ignored)
    .sort((a, b) => Number(isDir(b.type)) - Number(isDir(a.type)) || a.path.localeCompare(b.path))

  return (
    <Collapsible title={<><FolderOpen size={15} aria-hidden /> Files in the workspace</>}>
      {!ready ? <p className="empty-note">Files are read from the device while the workspace is ready and its device online.</p> : (
        <div className="workspace-files">
          <nav className="workspace-files-crumbs" aria-label="Folder">
            <button type="button" onClick={() => { setFolder(''); setFile(null) }}>root</button>
            {parts.map((part, index) => (
              <span key={index} className="flex items-center gap-1"><ChevronRight size={12} className="text-hint" aria-hidden />
                <button type="button" onClick={() => { setFolder(parts.slice(0, index + 1).join('/')); setFile(null) }}>{part}</button></span>
            ))}
          </nav>
          <div className="workspace-files-body">
            <ul className="workspace-files-list" aria-label="Entries">
              {tree.isPending ? <li><Skeleton label="Reading folder" /></li> : tree.isError ? <li className="empty-note">{tree.error instanceof ApiError ? tree.error.message : 'The folder could not be read.'}</li>
                : entries.length === 0 ? <li className="empty-note">Empty folder.</li>
                : entries.map((entry) => {
                  const name = entry.path.split('/').pop() ?? entry.path
                  const dir = isDir(entry.type)
                  return (
                    <li key={entry.path}>
                      <button type="button" aria-current={file === entry.path ? 'true' : undefined}
                        onClick={() => { if (dir) { setFolder(entry.path); setFile(null) } else setFile(entry.path) }}>
                        <FileGlyph path={entry.path} folder={dir} />
                        <span className="truncate">{name}</span>
                        {!dir && entry.size !== undefined && <small>{bytes(entry.size)}</small>}
                      </button>
                    </li>
                  )
                })}
              {tree.data?.truncated && <li className="empty-note">More entries than shown.</li>}
            </ul>
            <div className="workspace-files-view">
              {file === null ? <p className="empty-note">Choose a file to read it.</p>
                : content.isPending ? <Skeleton label="Reading file" />
                : content.isError ? <p className="empty-note">{content.error instanceof ApiError ? content.error.message : 'The file could not be read.'}</p>
                : content.data.binary ? <p className="empty-note">Binary file, {bytes(content.data.size)}.</p>
                : (
                  <>
                    <div className="workspace-files-head"><code className="mono truncate">{content.data.path}</code><span className="text-muted">{bytes(content.data.size)}</span>{content.data.content && <CopyButton text={content.data.content} label="Copy file" />}</div>
                    <pre className="prompt-box" style={{ maxHeight: 480 }} tabIndex={0} aria-label={`Contents of ${content.data.path}`}>{content.data.content}</pre>
                  </>
                )}
            </div>
          </div>
        </div>
      )}
    </Collapsible>
  )
}
