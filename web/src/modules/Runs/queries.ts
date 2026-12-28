import { useQuery } from '@tanstack/vue-query'
import { computed, type Ref } from 'vue'

import { api, ApiError, unwrap } from '@/modules/Api'

export function useRun(id: Ref<string>) {
  return useQuery({
    queryKey: ['run', id],
    queryFn: async () =>
      unwrap(await api.GET('/v1/runs/{id}', { params: { path: { id: id.value } } })),
  })
}

/** `null` for a 409: the run has no result to read from, not committed or deleted by retention. */
async function orNothing<T>(read: () => Promise<T>): Promise<T | null> {
  try {
    return await read()
  } catch (e) {
    if (e instanceof ApiError && e.status === 409) {
      return null
    }

    throw e
  }
}

/** The run's immutable result; `null` when it has none to show. */
export function useResult(id: Ref<string>) {
  return useQuery({
    queryKey: ['result', id],
    // A change without a run yet has no result to ask for.
    enabled: computed(() => id.value !== ''),
    queryFn: async () =>
      orNothing(async () =>
        unwrap(await api.GET('/v1/runs/{id}/result', { params: { path: { id: id.value } } })),
      ),
  })
}

/** The commits the result is bound to; `null` when it has none to show. */
export function useSnapshots(id: Ref<string>) {
  return useQuery({
    queryKey: ['snapshots', id],
    queryFn: async () =>
      orNothing(async () =>
        unwrap(await api.GET('/v1/runs/{id}/snapshots', { params: { path: { id: id.value } } })),
      ),
  })
}

export function useAttempts(id: Ref<string>) {
  return useQuery({
    queryKey: ['attempts', id],
    queryFn: async () =>
      unwrap(await api.GET('/v1/runs/{id}/attempts', { params: { path: { id: id.value } } })),
  })
}

/** Structured runtime comparisons, stability decisions, and browser artifacts; `null` on 409. */
export function useRunRuntime(id: Ref<string>) {
  return useQuery({
    queryKey: ['run-runtime', id],
    enabled: computed(() => id.value !== ''),
    queryFn: async () =>
      orNothing(async () =>
        unwrap(await api.GET('/v1/runs/{id}/runtime', { params: { path: { id: id.value } } })),
      ),
  })
}

export interface BrowserArtifactPayload {
  blob: Blob
  contentType: string
}

/** Fetches one redacted browser artifact using the active same-origin session. */
export async function fetchBrowserArtifact(
  runId: string,
  artifactId: string,
): Promise<BrowserArtifactPayload> {
  const { data, error, response } = await api.GET('/v1/runs/{id}/browser-artifacts/{artifact_id}', {
    params: { path: { id: runId, artifact_id: artifactId } },
    parseAs: 'blob',
  })
  if (!response.ok) {
    const body = error as
      { error?: { code?: string; message?: string; correlation_id?: string } } | undefined
    throw new ApiError(
      response.status,
      body?.error?.code ?? 'ARTIFACT_ERROR',
      body?.error?.message ?? (response.statusText || 'Could not load artifact'),
      body?.error?.correlation_id,
    )
  }
  const blob = data instanceof Blob ? data : new Blob([data ?? ''])
  const contentType =
    response.headers.get('content-type') || blob.type || 'application/octet-stream'
  return { blob, contentType }
}
