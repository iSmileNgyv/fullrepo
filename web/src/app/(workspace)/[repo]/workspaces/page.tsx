'use client'

import { useParams } from 'next/navigation'
import WorkspacesPage from '../../../../features/runtime/WorkspacesPage'

export default function Route() {
  const { repo } = useParams<{ repo: string }>()
  return <WorkspacesPage repo={repo} />
}
