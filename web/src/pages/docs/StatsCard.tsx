import { Box } from '../../components/ui'
import type { Stats } from '../../lib/api'

function Item({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs font-semibold uppercase text-muted">{label}</dt>
      <dd className="wrap-anywhere">{children}</dd>
    </div>
  )
}

export function StatsCard({ stats }: { stats: Stats }) {
  const f = stats.findings
  const sev = Object.entries(f.bySeverity).filter(([, n]) => n > 0)
  const fin = stats.tasks.finished
  return (
    <Box title="Numbers (computed by FullRepo)">
      <dl className="grid gap-3 p-3 text-sm sm:grid-cols-2">
        <Item label="Period (UTC)">{stats.period.from} – {stats.period.to}</Item>
        <Item label="Commits">
          {stats.commits.total} total · {stats.commits.human} human · {stats.commits.ai} AI{' '}
          <span className="text-xs text-muted">(human/AI from audit)</span>
        </Item>
        <Item label="Pull requests">
          {stats.pulls.opened} opened · {stats.pulls.merged} merged · {stats.pulls.closed} closed · {stats.pulls.openNow} open now
        </Item>
        <Item label="Findings">
          {f.new} new{sev.length > 0 && ` (${sev.map(([k, n]) => `${n} ${k}`).join(', ')})`} · closed: {f.closed.fixed} fixed,{' '}
          {f.closed.dismissed} dismissed, {f.closed.false_positive} false positive · {f.openNow} open now, {f.blockingNow} blocking
        </Item>
        <Item label="Docs">
          {stats.docs.updated} updated · {stats.docs.flaggedOutdated} flagged outdated · {stats.docs.outdatedNow} outdated now
        </Item>
        <Item label="Tasks">
          {stats.tasks.started} started · finished: {fin.done} done, {fin.failed} failed, {fin.cancelled} cancelled
        </Item>
        <Item label="Blocked by rules">
          {stats.blocked.total}
          {stats.blocked.byReason.length > 0 && ` (${stats.blocked.byReason.map((r) => `${r.reason}: ${r.count}`).join(', ')})`}
        </Item>
        {stats.commits.branches.length > 0 && (
          <Item label="Top branches">{stats.commits.branches.map((b) => `${b.branch} (${b.commits})`).join(', ')}</Item>
        )}
      </dl>
    </Box>
  )
}
