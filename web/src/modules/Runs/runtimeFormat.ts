import type { Schemas } from '@/modules/Api'

import { safeText } from './report'

export function formatScalar(value: Schemas['ScalarValue']): string {
  switch (value.type) {
    case 'null':
      return 'null'
    case 'bool':
      return value.value ? 'true' : 'false'
    case 'integer':
      return String(value.value)
    case 'decimal':
      return safeText(value.value)
    case 'text':
      return safeText(value.value)
  }
}

export function formatScalarDiff(diff: Schemas['ScalarDiff']): {
  field: string
  change: string
  base?: string
  head?: string
} {
  switch (diff.kind) {
    case 'added':
      return { field: safeText(diff.field), change: 'added', head: formatScalar(diff.head) }
    case 'removed':
      return { field: safeText(diff.field), change: 'removed', base: formatScalar(diff.base) }
    case 'changed':
      return {
        field: safeText(diff.field),
        change: 'changed',
        base: formatScalar(diff.base),
        head: formatScalar(diff.head),
      }
  }
}

export function verdictStatus(verdict: Schemas['RuntimeVerdict']): string {
  return verdict.status
}

export function verdictReason(verdict: Schemas['RuntimeVerdict']): string | null {
  return verdict.status === 'INCONCLUSIVE' ? verdict.reason : null
}

export function identityLabel(
  base: Schemas['ObservationIdentity'] | null | undefined,
  head: Schemas['ObservationIdentity'] | null | undefined,
): string {
  const id = head ?? base
  if (!id) return 'Runtime check'
  return `${safeText(id.profile_name)} / ${safeText(id.scenario_id)}`
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '0 B'
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`
}

export function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '0 ms'
  if (ms < 1000) return `${ms} ms`
  return `${(ms / 1000).toFixed(2)} s`
}

export function isPreviewableArtifact(contentType: string): 'image' | 'text' | null {
  if (contentType.startsWith('image/')) return 'image'
  if (contentType.startsWith('application/json') || contentType.startsWith('text/')) {
    return 'text'
  }
  return null
}

export function formatTextPreview(
  raw: string,
  contentType: string,
  maxChars = 65_536,
): {
  text: string
  truncated: boolean
} {
  let formatted = raw
  if (contentType.startsWith('application/json')) {
    try {
      formatted = JSON.stringify(JSON.parse(raw), null, 2)
    } catch {
      // Keep raw text when JSON is truncated or malformed.
    }
  }
  if (formatted.length <= maxChars) {
    return { text: formatted, truncated: false }
  }
  return { text: formatted.slice(0, maxChars), truncated: true }
}
