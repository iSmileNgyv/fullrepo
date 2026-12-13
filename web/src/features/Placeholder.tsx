'use client'

import { Construction } from 'lucide-react'
import { Box, Empty } from '../components/ui'

export default function Placeholder({ title, note }: { title: string; note: string }) {
  return (
    <div>
      <h1 className="mb-3 page-title">{title}</h1>
      <Box>
        <Empty>
          <Construction className="mx-auto mb-2 h-5 w-5" aria-hidden />
          {note}
        </Empty>
      </Box>
    </div>
  )
}
