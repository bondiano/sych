import { describe, expect, it } from 'vitest'

import { leadCopy } from '../leadCopy'

function flattenStrings(value: unknown, prefix = ''): [string, string][] {
  if (typeof value === 'string') {
    return [[prefix, value]]
  }

  if (value && typeof value === 'object') {
    return Object.entries(value).flatMap(([k, v]) =>
      flattenStrings(v, prefix ? `${prefix}.${k}` : k),
    )
  }

  return []
}

describe('leadCopy', () => {
  it('provides non-empty, distinct Russian and English strings for every entry', () => {
    const en = leadCopy('en')
    const ru = leadCopy('ru')
    const enEntries = flattenStrings(en)
    const ruEntries = flattenStrings(ru)

    expect(enEntries.length).toBeGreaterThan(0)
    expect(ruEntries.map(([k]) => k)).toEqual(enEntries.map(([k]) => k))

    for (let i = 0; i < enEntries.length; i += 1) {
      const [key, enText] = enEntries[i]!
      const [, ruText] = ruEntries[i]!
      expect(enText.trim().length, `en.${key}`).toBeGreaterThan(0)
      expect(ruText.trim().length, `ru.${key}`).toBeGreaterThan(0)
      expect(ruText, `ru.${key} differs from en.${key}`).not.toBe(enText)
    }

    expect(en.reviewMode).toBe('Review mode')
    expect(ru.reviewMode).toBe('Режим ревью')
    expect(en.modeLabels.fast_static).toContain('fast_static')
    expect(en.modeLabels.standard).toContain('standard')
    expect(en.modeLabels.deep_verification).toContain('deep_verification')
    expect(ru.modeLabels.fast_static).toContain('fast_static')
    expect(ru.modeLabels.standard).toContain('standard')
    expect(ru.modeLabels.deep_verification).toContain('deep_verification')
  })
})
