export type Tone = 'ok' | 'warn' | 'bad' | 'off'

// By meaning: settled well, needs a look, blocking, no longer in play. Anything else is neutral,
// never shown as fine.
const TONES = new Map<string, Tone>([
  ['COMPLETED', 'ok'],
  ['COMPLETE_FOR_SCOPE', 'ok'],
  ['NO_BLOCKING_FINDINGS_IN_SCOPE', 'ok'],
  ['RESOLVED', 'ok'],
  ['SUPPORTED', 'ok'],
  ['DELIVERED', 'ok'],
  ['SETTLED', 'ok'],
  ['FIXED', 'ok'],
  ['PARTIAL', 'warn'],
  ['NEEDS_EVIDENCE', 'warn'],
  ['UNKNOWN', 'warn'],
  ['OPEN', 'warn'],
  ['MEDIUM', 'warn'],
  ['UNCERTAIN', 'warn'],
  ['RESERVED', 'warn'],
  ['WAITING_EVIDENCE', 'warn'],
  ['EXPIRING', 'warn'],
  ['REMAINING', 'warn'],
  ['ATTENTION_REQUIRED', 'bad'],
  ['FAILED', 'bad'],
  ['VIOLATED', 'bad'],
  ['HIGH', 'bad'],
  ['CRITICAL', 'bad'],
  ['UNAVAILABLE', 'bad'],
  ['NEW', 'bad'],
  ['CANCELLED', 'off'],
  ['SUPERSEDED', 'off'],
  ['DISMISSED', 'off'],
  ['OBSOLETE', 'off'],
  ['NOT_APPLICABLE', 'off'],
  ['RELEASED', 'off'],
  ['STALE', 'off'],
  ['EXPIRED', 'off'],
  ['REVOKED', 'off'],
  ['NOT_COMPARABLE', 'off'],
  ['ACCEPTED_RISK', 'off'],
  ['PROPOSED_FIX', 'ok'],
  ['MERGED_OPEN', 'warn'],
  ['REOBSERVED_MERGED', 'warn'],
  ['CHECKED_OPEN', 'warn'],
  ['CONFIRMED', 'warn'],
  ['STILL_OPEN', 'warn'],
  ['UNRELATED_CHANGE', 'off'],
  ['PARTIAL_REVIEW', 'warn'],
  ['AMBIGUOUS_RENAME', 'warn'],
  ['MISSING_CHECK', 'warn'],
  ['INCOMPATIBLE_RULE_VERSION', 'warn'],
  ['STABLE_EQUAL', 'ok'],
  ['IDENTICAL', 'ok'],
  ['STABLE_CHANGE_NO_REGRESSION', 'warn'],
  ['CHANGED', 'warn'],
  ['INCOMPLETE', 'warn'],
  ['INCONCLUSIVE', 'warn'],
  ['FLAKY_BASE', 'warn'],
  ['FLAKY_HEAD', 'warn'],
  ['PRE_EXISTING_FAILURE', 'warn'],
  ['CONFIRMED_REGRESSION', 'bad'],
])

export function tone(value: string | null | undefined): Tone | undefined {
  return value ? TONES.get(value) : undefined
}

/** `ATTENTION_REQUIRED` as `attention required`; nothing as `—`. */
export function label(value: string | null | undefined): string {
  return value ? value.toLowerCase().replace(/_/g, ' ') : '—'
}
