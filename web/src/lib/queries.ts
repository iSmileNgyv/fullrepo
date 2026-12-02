import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { api } from './api'
import type { FindingsQuery } from './api'

export const useFindings = (repo: string, filters: Omit<FindingsQuery, 'before'>) =>
  useInfiniteQuery({
    queryKey: ['findings', repo, 'list', filters],
    initialPageParam: undefined as number | undefined,
    queryFn: ({ pageParam }) => api.findings(repo, { ...filters, before: pageParam }),
    getNextPageParam: (last) => last.nextBefore ?? undefined,
  })

export const useRefs = (repo: string) =>
  useQuery({ queryKey: ['refs', repo], queryFn: () => api.refs(repo) })

export const useRepo = (repo: string) =>
  useQuery({ queryKey: ['repo', repo], queryFn: () => api.repository(repo) })

export const usePermissions = (repo: string) =>
  useQuery({
    queryKey: ['perm', repo],
    queryFn: () => api.effectivePermissions(repo),
    staleTime: 60_000,
  })

export const useSelf = () =>
  useQuery({
    queryKey: ['self'],
    queryFn: api.self,
    staleTime: 5 * 60_000,
    retry: false,
  })
