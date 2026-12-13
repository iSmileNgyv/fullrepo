'use client'

import { useState } from 'react'
import Link from 'next/link'
import { useQuery } from '@tanstack/react-query'
import { Cpu, Download, Puzzle, Server, Terminal } from 'lucide-react'
import { api, ApiError } from '../../lib/api'
import type { DownloadArtifact, DownloadManifest } from '../../lib/api'
import { dayLabel } from '../../lib/format'
import { CopyButton, ErrorBox, PageHeader, Skeleton, Stat } from '../../components/ui'
import Markdown from '../../components/Markdown'
import { Collapsible, bytes } from '../../components/runtimeParts'

const componentLabel: Record<string, string> = { cli: 'fr CLI', vscode: 'VS Code extension', server: 'Server' }
const osLabel: Record<string, string> = { macos: 'macOS', linux: 'Linux', windows: 'Windows', any: 'Any' }

const groups: { component: string; title: string; note?: string }[] = [
  { component: 'cli', title: 'fr CLI and native agent', note: 'The native agent (fr agent) is inside the CLI build where marked; it is not in Windows builds.' },
  { component: 'vscode', title: 'VS Code extension' },
  { component: 'server', title: 'Server' },
]

function Artifacts({ artifacts }: { artifacts: DownloadArtifact[] }) {
  const known = new Set(groups.map((group) => group.component))
  const sections = [...groups, ...[...new Set(artifacts.map((artifact) => artifact.component))].filter((component) => !known.has(component)).map((component) => ({ component, title: component, note: undefined }))]
    .map((group) => ({ ...group, items: artifacts.filter((artifact) => artifact.component === group.component) }))
    .filter((group) => group.items.length)
  return <>{sections.map((group) => (
    <div key={group.component} className="artifact-group">
      <h3 className="artifact-group-title">{group.title}{group.note && <span className="section-note"> · {group.note}</span>}</h3>
      <ArtifactTable artifacts={group.items} />
    </div>
  ))}</>
}

function ArtifactTable({ artifacts }: { artifacts: DownloadArtifact[] }) {
  return (
    <div className="dt-wrap" style={{ border: 0, borderRadius: 0 }}>
      <table className="dt">
        <thead>
          <tr>
            <th scope="col">File</th>
            <th scope="col">Platform</th>
            <th scope="col" className="num hide-sm">Size</th>
            <th scope="col" className="hide-sm hide-md">SHA-256</th>
          </tr>
        </thead>
        <tbody>
          {artifacts.map((artifact) => (
            <tr key={artifact.name}>
              <td className="fill">
                {artifact.url
                  ? <a className="dt-primary" href={artifact.url} download><Download size={14} className="text-muted" aria-hidden /><span className="min-w-0"><strong className="mono" style={{ fontSize: 12.5 }}>{artifact.name}</strong><small>{componentLabel[artifact.component] ?? artifact.component}{artifact.component === 'cli' && (artifact.agent ? ' · includes native agent' : ' · CLI only, no native agent')}</small></span></a>
                  : <span className="mono">{artifact.name}</span>}
              </td>
              <td className="whitespace-nowrap">{osLabel[artifact.os] ?? artifact.os}{artifact.arch !== 'any' && <span className="text-muted"> · {artifact.arch}</span>}</td>
              <td className="num hide-sm text-muted">{bytes(artifact.size)}</td>
              <td className="hide-sm hide-md"><span className="flex items-center gap-1"><code className="mono text-muted" title={artifact.sha256}>{artifact.sha256.slice(0, 16)}…</code><CopyButton text={artifact.sha256} label={`Copy SHA-256 of ${artifact.name}`} /></span></td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

function Release({ release, latest }: { release: DownloadManifest; latest: boolean }) {
  return (
    <Collapsible defaultOpenOnMobile={latest}
      title={<><span className="mono">v{release.version}</span>{latest && <span className="chip chip--good">Latest {release.channel}</span>}{!latest && <span className="chip">{release.channel}</span>}</>}
      meta={release.publishedAt && dayLabel(release.publishedAt)}>
      {release.notes && <div className="panel-body md" style={{ borderBottom: '1px solid var(--line)' }}><Markdown text={release.notes} /></div>}
      <Artifacts artifacts={release.artifacts} />
      {(release.compatibility.minimumServer || release.compatibility.minimumCli) && (
        <footer className="panel-footer">
          {release.compatibility.minimumServer && <>Needs server {release.compatibility.minimumServer} or newer. </>}
          {release.compatibility.minimumCli && <>Needs CLI {release.compatibility.minimumCli} or newer.</>}
        </footer>
      )}
    </Collapsible>
  )
}

export default function DownloadsPage() {
  const version = useQuery({ queryKey: ['version'], queryFn: api.version })
  const repositories = useQuery({ queryKey: ['repositories'], queryFn: api.repositories, retry: false })
  const downloads = useQuery({ queryKey: ['downloads'], queryFn: api.downloads, retry: false })
  const [channel, setChannel] = useState<'stable' | 'beta'>('stable')
  const origin = typeof window === 'undefined' ? '' : window.location.origin
  const install = `curl -fsSL ${origin}/install.sh | sh`
  const releases = (downloads.data?.releases ?? []).filter((release) => channel === 'beta' || release.channel === 'stable')
  const ordered = [...(downloads.data?.releases ?? [])].sort((a, b) => Date.parse(b.publishedAt ?? '') - Date.parse(a.publishedAt ?? '') || 0)
  const latestOf = (component: string) => ordered.find((release) => release.channel === 'stable' && release.artifacts.some((item) => item.component === component))
  const released = (component: string) => downloads.data ? (latestOf(component) ? `v${latestOf(component)!.version}` : 'None') : downloads.isError ? '—' : undefined
  const agent = ordered.find((release) => release.channel === 'stable' && release.artifacts.some((item) => item.agent))
  const latest = channel === 'beta' ? downloads.data?.latest.beta ?? downloads.data?.latest.stable : downloads.data?.latest.stable

  return (
    <>
      <PageHeader title="Downloads" subtitle="The fr CLI with the native agent, the VS Code extension and server builds published on this server" />
      <div className="stat-strip" aria-label="Versions">
        <Stat icon={Server} label="Server (this one)" value={version.data ? `v${version.data.version}` : version.isError ? '—' : undefined}
          meta={version.data && `Accepts CLI and agents from v${version.data.minimumClient}`} />
        <Stat icon={Terminal} label="fr CLI" value={released('cli')} meta={latestOf('cli') && `Latest ${latestOf('cli')!.channel} release`} />
        <Stat icon={Cpu} label="Native agent" value={agent ? `v${agent.version}` : downloads.data ? 'None' : downloads.isError ? '—' : undefined}
          meta={agent && `Inside fr for ${[...new Set(agent.artifacts.filter((item) => item.agent).map((item) => osLabel[item.os] ?? item.os))].join(', ')}`} />
        <Stat icon={Puzzle} label="VS Code extension" value={released('vscode')} meta={latestOf('vscode')?.compatibility.minimumCli && `Needs fr ${latestOf('vscode')!.compatibility.minimumCli} or newer`} />
      </div>

      {downloads.data && <section className="panel section" aria-labelledby="install-title">
        <header className="panel-header"><h2 id="install-title" className="panel-title"><Terminal size={15} aria-hidden /> Install on macOS or Linux</h2></header>
        <div className="panel-body flex items-center gap-2">
          <code className="mono grow truncate rounded-md bg-inset px-3 py-2" title={install}>{install}</code>
          <CopyButton text={install} label="Copy install command" />
        </div>
        <footer className="panel-footer">{repositories.data?.some((repo) => repo.key === 'downloads') && <><Link href="/downloads/tree">Open the release repository</Link> · </>}Then <code className="mono">fr login</code> and, to run workspaces on this computer, <code className="mono">fr agent setup</code>.</footer>
      </section>}

      <section className="section" aria-label="Releases">
        <div className="section-header">
          <h2 className="section-title">Releases</h2>
          <div className="segmented" role="group" aria-label="Channel">
            {(['stable', 'beta'] as const).map((item) => (
              <button key={item} type="button" aria-pressed={channel === item} onClick={() => setChannel(item)}>{item === 'stable' ? 'Stable' : 'Beta and stable'}</button>
            ))}
          </div>
        </div>
        {downloads.isPending ? <Skeleton label="Loading releases" /> : downloads.isError ? (
          downloads.error instanceof ApiError && downloads.error.status === 404
            ? <div className="panel"><p className="empty-note"><strong>Downloads are not published on this server</strong>Set <code className="mono">releases.downloads-repository</code> to publish them.</p></div>
            : <ErrorBox error={downloads.error} />
        ) : releases.length === 0 ? <div className="panel"><p className="empty-note">No published releases on this channel.</p></div> : (
          <div className="stack" style={{ gap: 12 }}>
            {releases.map((release) => <Release key={release.version} release={release} latest={release.version === latest} />)}
          </div>
        )}
      </section>
    </>
  )
}
