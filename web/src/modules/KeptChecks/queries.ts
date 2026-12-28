import { useMutation, useQuery, useQueryClient } from '@tanstack/vue-query'
import { computed, type Ref } from 'vue'

import { api, unwrap, type Schemas } from '@/modules/Api'

export type KeptCheckStateFilter = Schemas['KeptCheckState']

/** Filter values exposed in the state picker and URL query (`all` clears the filter). */
export const KEPT_CHECK_STATE_OPTIONS = [
  { value: 'active', label: 'Active' },
  { value: 'retired', label: 'Retired' },
] as const

/** Map a URL state parameter (`active`, `retired`, or uppercase API values) to the API enum. */
export function parseKeptCheckState(raw: string | undefined): KeptCheckStateFilter | undefined {
  if (!raw) return undefined
  const upper = raw.toUpperCase()
  if (upper === 'ACTIVE' || upper === 'RETIRED') return upper
  return undefined
}

/** Kept regression checks of one repository, optionally filtered by lifecycle state. */
export function useKeptChecks(
  repositoryId: Ref<number | undefined>,
  state: Ref<KeptCheckStateFilter | undefined>,
) {
  return useQuery({
    queryKey: ['kept-checks', repositoryId, state],
    enabled: computed(() => repositoryId.value !== undefined),
    queryFn: async () =>
      unwrap(
        await api.GET('/v1/repositories/{id}/kept-checks', {
          params: {
            path: { id: repositoryId.value ?? 0 },
            query: state.value ? { state: state.value } : undefined,
          },
        }),
      ),
  })
}

export interface CreateKeptCheck {
  repositoryId: number
  body: Schemas['CreateKeptCheckRequest']
  /** One per submitted content: a retry replays, never creates twice. */
  key: string
}

/** Persist a confirmed executed regression finding as a repository kept check (maintainer). */
export function useCreateKeptCheck() {
  const queries = useQueryClient()
  return useMutation({
    mutationFn: async ({ repositoryId, body, key }: CreateKeptCheck) =>
      unwrap(
        await api.POST('/v1/repositories/{id}/kept-checks', {
          params: {
            path: { id: repositoryId },
            header: { 'Idempotency-Key': key },
          },
          body,
        }),
      ),
    onSuccess: () => queries.invalidateQueries({ queryKey: ['kept-checks'] }),
  })
}

export interface RetireKeptCheck {
  checkId: string
  body: Schemas['RetireKeptCheckRequest']
  /** One per submitted reason: a retry replays, never duplicates. */
  key: string
}

/** Retire an active kept regression check with an audit reason (maintainer). */
export function useRetireKeptCheck() {
  const queries = useQueryClient()
  return useMutation({
    mutationFn: async ({ checkId, body, key }: RetireKeptCheck) =>
      unwrap(
        await api.POST('/v1/kept-checks/{check_id}/retire', {
          params: {
            path: { check_id: checkId },
            header: { 'Idempotency-Key': key },
          },
          body,
        }),
      ),
    onSuccess: () => queries.invalidateQueries({ queryKey: ['kept-checks'] }),
  })
}
