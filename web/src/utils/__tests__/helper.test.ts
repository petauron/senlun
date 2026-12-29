import { describe, expect, it } from 'vitest'
import {
  formatBytes,
  formatBytesPerSecondSplit,
  formatBytesPerSecondWithConfig,
  formatBytesSplit,
  formatBytesWithConfig,
  formatTrafficQuota,
} from '../helper'

describe('byte formatting utilities', () => {
  it('formats zero, negative, and non-finite inputs safely', () => {
    const invalidValues = [
      0,
      -1,
      -1024,
      Number.NaN,
      Number.POSITIVE_INFINITY,
      Number.NEGATIVE_INFINITY,
    ]
    for (const invalid of invalidValues) {
      expect(formatBytes(invalid)).toBe('0 B')
      expect(formatBytesWithConfig(invalid)).toBe('0 B')
      expect(formatBytesSplit(invalid)).toEqual({ value: '0', unit: 'B' })
      expect(formatBytesPerSecondWithConfig(invalid)).toBe('0 B/s')
      expect(formatBytesPerSecondSplit(invalid)).toEqual({ value: '0', unit: 'B/s' })
      expect(formatTrafficQuota(invalid)).toBe('0B')
    }
  })

  it('keeps sub-byte values in B instead of overflowing to PB', () => {
    expect(formatBytes(0.2)).toBe('0.2 B')
    expect(formatBytesWithConfig(0.2)).toBe('0 B')
    expect(formatBytesWithConfig(0.2, { B: 1 })).toBe('0.2 B')
    expect(formatBytesSplit(0.2, { B: 1 })).toEqual({ value: '0.2', unit: 'B' })
    expect(formatBytesPerSecondWithConfig(0.2, { B: 1 })).toBe('0.2 B/s')
    expect(formatBytesPerSecondSplit(0.2, { B: 1 })).toEqual({ value: '0.2', unit: 'B/s' })
  })

  it('preserves standard unit scaling and clamps oversized values to PB', () => {
    expect(formatBytes(1)).toBe('1.0 B')
    expect(formatBytes(1024)).toBe('1.0 KB')
    expect(formatBytes(1536, 2)).toBe('1.50 KB')
    expect(formatBytesWithConfig(1536, { KB: 1 })).toBe('1.5 KB')
    expect(formatBytesSplit(1024 ** 3, { GB: 1 })).toEqual({ value: '1.0', unit: 'GB' })
    expect(formatBytes(1024 ** 5)).toBe('1.0 PB')
    expect(formatBytes(1024 ** 6)).toBe('1024.0 PB')
    expect(formatBytesWithConfig(1024 ** 6, { TB: 1 })).toBe('1024.0 PB')
    expect(formatBytesSplit(1024 ** 6, { TB: 2 })).toEqual({ value: '1024.00', unit: 'PB' })
  })
})
