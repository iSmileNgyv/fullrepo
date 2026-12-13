import type { Metadata } from 'next'
import { Suspense } from 'react'
import '@fontsource-variable/geist'
import '@fontsource-variable/geist-mono'
import '../index.css'
import '../workbench.css'
import '../design.css'
import { Providers } from './providers'
import { Skeleton } from '../components/ui'

export const metadata: Metadata = {
  title: { default: 'FullRepo', template: '%s · FullRepo' },
  description: 'Browse source, review changes, and manage repository access in FullRepo.',
}

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en" suppressHydrationWarning>
      <body>
        <Providers>
          <Suspense fallback={<Skeleton />}>{children}</Suspense>
        </Providers>
      </body>
    </html>
  )
}
