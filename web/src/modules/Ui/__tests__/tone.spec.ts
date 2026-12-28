import { describe, expect, it } from 'vitest'

import { label, tone, type Tone } from '../lib/tone'

const EXPECTED_TONES: ReadonlyArray<readonly [string, Tone]> = [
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
  ['MET', 'ok'],
  ['CHECK_MANUALLY', 'warn'],
  ['MISSING', 'bad'],
  ['INTENDED_CHANGE_MATCHED', 'ok'],
  ['REQUIREMENT_SATISFIED_NO_BASELINE', 'ok'],
  ['REQUIREMENT_MISMATCH', 'bad'],
  ['REQUIREMENT_VIOLATED_NO_BASELINE', 'bad'],
  ['PASSED', 'ok'],
  ['REINTRODUCED_REGRESSION', 'bad'],
  ['STALE_BASELINE', 'warn'],
  ['SKIPPED', 'off'],
  ['ADVICE_REGRESSION', 'bad'],
  ['ADVICE_REVISION', 'warn'],
  ['NEW_OCCURRENCE_ELSEWHERE', 'warn'],
  ['REPEATED_OCCURRENCE', 'off'],
  ['EXECUTED_REGRESSION', 'bad'],
  ['STATIC_REGRESSION', 'bad'],
  ['HYPOTHESIS', 'warn'],
]

describe('tone', () => {
  it('maps every known status, severity, and history state to its semantic tone', () => {
    for (const [value, expected] of EXPECTED_TONES) {
      expect(tone(value)).toBe(expected)
    }
  })

  it('leaves an unmapped or empty value neutral and formats labels', () => {
    expect(tone('SOMETHING_NEW')).toBeUndefined()
    expect(tone('constructor')).toBeUndefined()
    expect(tone('')).toBeUndefined()
    expect(tone(null)).toBeUndefined()
    expect(tone(undefined)).toBeUndefined()
    expect(label('NEEDS_EVIDENCE')).toBe('needs evidence')
    expect(label('NOT_COMPARABLE')).toBe('not comparable')
    expect(label('')).toBe('—')
    expect(label(null)).toBe('—')
    expect(label(undefined)).toBe('—')
  })
})
