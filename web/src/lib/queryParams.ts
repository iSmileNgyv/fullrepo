'use client'

import { useSearchParams } from 'next/navigation'

/** Next integrates native history changes with useSearchParams for client-only filters. */
export function useQueryParams() {
  const params = useSearchParams()
  const setParams = (value: URLSearchParams | Record<string, string>) => {
    const url = new URL(window.location.href)
    url.search = new URLSearchParams(value).toString()
    window.history.pushState(null, '', url)
  }
  return [params, setParams] as const
}
