'use client'

import { btn } from '../components/ui'

export default function RouteError({ reset }: { reset: () => void }) {
  return (
    <main className="mx-auto max-w-md px-5 py-20" role="alert">
      <h1 className="page-title">This page could not load</h1>
      <button className={`${btn} mt-4`} onClick={reset}>Try again</button>
    </main>
  )
}
