'use client'

import { useParams } from 'next/navigation'
import ExecutionsPage from '../../../../features/runtime/ExecutionsPage'

export default function Route() {
  const { repo } = useParams<{ repo: string }>()
  return <ExecutionsPage repo={repo} />
}
