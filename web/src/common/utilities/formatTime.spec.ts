import { describe, expect, it } from 'vitest'

import { formatAge, formatTime } from './formatTime'

describe('formatTime', () => {
  it('formats Unix seconds and ISO-8601 strings identically', () => {
    const seconds = 1_775_044_800 // 2026-04-01T12:00:00Z
    const iso = '2026-04-01T12:00:00Z'
    expect(formatTime(iso)).toBe(formatTime(seconds))
    expect(formatTime(iso)).not.toBe('—')
  })

  it('returns an em dash for absent or unparseable values', () => {
    expect(formatTime(null)).toBe('—')
    expect(formatTime(undefined)).toBe('—')
    expect(formatTime('')).toBe('—')
    expect(formatTime('not-a-timestamp')).toBe('—')
  })
})

describe('formatAge', () => {
  it('formats durations across seconds, minutes, hours, and days', () => {
    expect(formatAge(45)).toBe('45 s')
    expect(formatAge(720)).toBe('12 min')
    expect(formatAge(10_800)).toBe('3 h')
    expect(formatAge(172_800)).toBe('2 d')
  })
})
