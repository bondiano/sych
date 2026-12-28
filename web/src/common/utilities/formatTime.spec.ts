import { describe, expect, it } from 'vitest'

import { formatAge, formatTime } from './formatTime'

describe('formatTime', () => {
  it('formats Unix seconds and ISO-8601 strings with medium date and short time', () => {
    const seconds = 1_775_046_840 // 2026-04-01T12:34:00Z
    const iso = '2026-04-01T12:34:00Z'
    const expected = new Intl.DateTimeFormat('en-GB', {
      dateStyle: 'medium',
      timeStyle: 'short',
    }).format(seconds * 1000)

    expect(formatTime(seconds)).toBe(expected)
    expect(formatTime(iso)).toBe(expected)
    expect(formatTime(iso)).toContain('2026')
    expect(formatTime(iso)).toContain(':')
  })

  it('returns an em dash for absent, non-finite, or unparseable values', () => {
    expect(formatTime(null)).toBe('—')
    expect(formatTime(undefined)).toBe('—')
    expect(formatTime(Number.NaN)).toBe('—')
    expect(formatTime(Number.POSITIVE_INFINITY)).toBe('—')
    expect(formatTime('')).toBe('—')
    expect(formatTime('not-a-timestamp')).toBe('—')
  })
})

describe('formatAge', () => {
  it('formats durations across seconds, minutes, hours, and days including boundaries', () => {
    expect(formatAge(45)).toBe('45 s')
    expect(formatAge(59)).toBe('59 s')
    expect(formatAge(60)).toBe('1 min')
    expect(formatAge(720)).toBe('12 min')
    expect(formatAge(3599)).toBe('60 min')
    expect(formatAge(3600)).toBe('1 h')
    expect(formatAge(10_800)).toBe('3 h')
    expect(formatAge(86_399)).toBe('24 h')
    expect(formatAge(86_400)).toBe('1 d')
    expect(formatAge(172_800)).toBe('2 d')
  })
})
