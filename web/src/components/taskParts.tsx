import type { TaskFinishStatus, TaskToken } from '../lib/api'
import { parseDate } from '../lib/format'
import { Badge } from './ui'

export const taskFinishLabels = {
  done: 'Done',
  failed: 'Failed',
  cancelled: 'Cancelled',
} satisfies Record<TaskFinishStatus, string>

export function TaskFinishBadge({ status }: { status: TaskFinishStatus }) {
  const tones = { done: 'good', failed: 'bad', cancelled: 'neutral' } as const
  return <Badge tone={tones[status]}>{taskFinishLabels[status]}</Badge>
}

export function TaskTokenStatusBadge({ token }: { token: TaskToken }) {
  if (token.finishStatus) return <TaskFinishBadge status={token.finishStatus} />
  if (token.revoked) return <Badge tone="bad">Revoked</Badge>
  const expiry = parseDate(token.expiresAt)
  if (expiry && expiry.getTime() <= Date.now()) return <Badge>Expired</Badge>
  return <Badge tone="good">Active</Badge>
}
