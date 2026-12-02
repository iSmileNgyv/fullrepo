import { useQuery } from '@tanstack/react-query'
import { api } from './api'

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
