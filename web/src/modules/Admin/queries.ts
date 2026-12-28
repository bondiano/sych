import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/vue-query'
import type { Ref } from 'vue'

import { api, idempotencyKey, unwrap, type Schemas } from '@/modules/Api'

/** The tenant's GitHub connections as the server runs them; an operator's view. */
export function useConnections() {
  return useQuery({
    queryKey: ['admin', 'connections'],
    queryFn: async () => unwrap(await api.GET('/v1/admin/connections')),
  })
}

export interface DeliveryFilter {
  connection_id?: string
  decision?: string
}

export const DECISIONS = [
  'SCHEDULED',
  'NO_CHANGE',
  'IGNORED',
  'BOT_COMMENT',
  'NO_REPOSITORY',
  'REPOSITORY_NOT_ALLOWED',
] as const

/** Webhook deliveries newest first, a page at a time; kept 30 days. */
export function useDeliveries(filter: Ref<DeliveryFilter>) {
  return useInfiniteQuery({
    queryKey: ['admin', 'deliveries', filter],
    initialPageParam: undefined as number | undefined,
    queryFn: async ({ pageParam }) => {
      const query = { ...filter.value, before: pageParam }
      return unwrap(await api.GET('/v1/admin/deliveries', { params: { query } }))
    },
    getNextPageParam: (page) => page.next_before ?? undefined,
  })
}

/** The effective server config with secrets named, never shown. */
export function useEffectiveConfig() {
  return useQuery({
    queryKey: ['admin', 'config'],
    queryFn: async () => unwrap(await api.GET('/v1/admin/config')),
  })
}

/** Registered remote execution workers of the tenant, newest first. */
export function useWorkers() {
  return useQuery({
    queryKey: ['admin', 'workers'],
    queryFn: async () => unwrap(await api.GET('/v1/admin/workers')),
  })
}

interface RegisterWorkerInput {
  body: Schemas['RegisterWorkerRequest']
  /** One per submitted registration: a retry replays the first response rather than duplicating. */
  key: string
}

/** Register an isolated execution worker; returns its one-time bearer token alongside metadata. */
export function useRegisterWorker() {
  const queries = useQueryClient()
  return useMutation({
    mutationFn: async ({ body, key }: RegisterWorkerInput) =>
      unwrap(
        await api.POST('/v1/admin/workers', {
          params: { header: { 'Idempotency-Key': key } },
          body,
        }),
      ),
    onSuccess: () => queries.invalidateQueries({ queryKey: ['admin', 'workers'] }),
  })
}

interface DrainWorkerInput {
  workerId: string
  body?: Schemas['DrainWorkerRequest']
  key?: string
}

/** Stop assigning new checks to a worker while letting in-flight leases finish. */
export function useDrainWorker() {
  const queries = useQueryClient()
  return useMutation({
    mutationFn: async ({ workerId, body, key }: DrainWorkerInput) =>
      unwrap(
        await api.POST('/v1/admin/workers/{worker_id}/drain', {
          params: {
            path: { worker_id: workerId },
            header: { 'Idempotency-Key': key ?? idempotencyKey() },
          },
          body: body ?? {},
        }),
      ),
    onSuccess: () => queries.invalidateQueries({ queryKey: ['admin', 'workers'] }),
  })
}

interface RevokeWorkerInput {
  workerId: string
  body: Schemas['RevokeWorkerRequest']
  /** One per revocation decision; a retry replays safely. */
  key: string
}

/** Immediately revoke a worker's credentials and reclaim its active check assignments. */
export function useRevokeWorker() {
  const queries = useQueryClient()
  return useMutation({
    mutationFn: async ({ workerId, body, key }: RevokeWorkerInput) =>
      unwrap(
        await api.POST('/v1/admin/workers/{worker_id}/revoke', {
          params: {
            path: { worker_id: workerId },
            header: { 'Idempotency-Key': key },
          },
          body,
        }),
      ),
    onSuccess: () =>
      Promise.all([
        queries.invalidateQueries({ queryKey: ['admin', 'workers'] }),
        queries.invalidateQueries({ queryKey: ['admin', 'assignments'] }),
      ]),
  })
}

/** Cached clean runtime environment templates of the tenant. */
export function useEnvironments() {
  return useQuery({
    queryKey: ['admin', 'environments'],
    queryFn: async () => unwrap(await api.GET('/v1/admin/environments')),
  })
}

/** Bounded remote check assignments of the tenant. */
export function useAssignments() {
  return useQuery({
    queryKey: ['admin', 'assignments'],
    queryFn: async () => unwrap(await api.GET('/v1/admin/assignments')),
  })
}
