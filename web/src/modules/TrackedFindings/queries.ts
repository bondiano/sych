import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/vue-query'
import { type Ref } from 'vue'

import { api, unwrap, type Schemas } from '@/modules/Api'

export interface TrackedFindingFilter {
  repository_id?: number
  target_branch?: string
  state?: string
  severity?: string
  category?: string
  rule_id?: string
  path?: string
}

/** Repository tracked findings newest first, a page at a time, with scope counts. */
export function useTrackedFindings(filter: Ref<TrackedFindingFilter>) {
  return useInfiniteQuery({
    queryKey: ['tracked-findings', filter],
    initialPageParam: undefined as number | undefined,
    queryFn: async ({ pageParam }) => {
      const query = { ...filter.value, before: pageParam }
      return unwrap(await api.GET('/v1/tracked-findings', { params: { query } }))
    },
    getNextPageParam: (page) => page.next_before ?? undefined,
  })
}

export function useTrackedFinding(id: Ref<number>) {
  return useQuery({
    queryKey: ['tracked-finding', id],
    queryFn: async () =>
      unwrap(await api.GET('/v1/tracked-findings/{id}', { params: { path: { id: id.value } } })),
  })
}

export interface AcceptRiskSubmission {
  body: Schemas['AcceptTrackedFindingRiskRequest']
  /** One per submitted content: a retry replays, never records twice. */
  key: string
}

/** Explicitly accept risk on an open tracked finding, distinct from a verified fix. */
export function useAcceptTrackedRisk(id: Ref<number>) {
  const queries = useQueryClient()
  return useMutation({
    mutationFn: async ({ body, key }: AcceptRiskSubmission) =>
      unwrap(
        await api.POST('/v1/tracked-findings/{id}/accept-risk', {
          params: { path: { id: id.value }, header: { 'Idempotency-Key': key } },
          body,
        }),
      ),
    onSuccess: () => queries.invalidateQueries({ predicate: (q) => q.queryKey[0] !== 'me' }),
  })
}
