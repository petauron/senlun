import { describe, expect, it } from 'vitest'
import { getIpClassificationDisplay, normalizeIpClassification } from '../nodeBadges'

describe('nodeBadges IP classification helpers', () => {
  it('normalizes valid classification payloads and rejects invalid types', () => {
    expect(normalizeIpClassification({
      type: 'broadcast',
      label: '广播 IP',
      geolocated_country_code: 'jp',
      registered_country_code: 'us',
      source: 'country_comparison',
    })).toEqual({
      type: 'broadcast',
      label: '广播 IP',
      geolocated_country_code: 'JP',
      registered_country_code: 'US',
      source: 'country_comparison',
    })

    expect(normalizeIpClassification({
      type: 'native',
      label: '',
      geolocated_country_code: 'invalid',
      registered_country_code: null,
      source: 'unexpected',
    })).toEqual({
      type: 'native',
      label: '原生 IP',
      geolocated_country_code: null,
      registered_country_code: null,
      source: 'unavailable',
    })

    expect(normalizeIpClassification({ type: 'other', label: '其他' })).toBeNull()
    expect(normalizeIpClassification(null)).toBeNull()
  })

  it('formats native, broadcast, and anycast classifications with compact badges and details', () => {
    const native = getIpClassificationDisplay({
      type: 'native',
      label: '原生 IP',
      geolocated_country_code: 'JP',
      registered_country_code: 'JP',
      source: 'country_comparison',
    }, true)
    expect(native.known).toBe(true)
    expect(native.shortLabel).toBe('原生')
    expect(native.label).toBe('原生 IP')
    expect(native.detail).toBe('注册 JP · 定位 JP')

    const broadcast = getIpClassificationDisplay({
      type: 'broadcast',
      label: '广播 IP',
      geolocated_country_code: 'JP',
      registered_country_code: 'US',
      source: 'country_comparison',
    }, true)
    expect(broadcast.known).toBe(true)
    expect(broadcast.shortLabel).toBe('广播')
    expect(broadcast.label).toBe('广播 IP')
    expect(broadcast.detail).toBe('注册 US · 定位 JP')

    const anycast = getIpClassificationDisplay({
      type: 'anycast',
      label: '任播 IP',
      geolocated_country_code: 'SG',
      registered_country_code: null,
      source: 'provider_verdict',
    }, true)
    expect(anycast.known).toBe(true)
    expect(anycast.shortLabel).toBe('任播')
    expect(anycast.label).toBe('任播 IP')
    expect(anycast.detail).toBe('定位 SG')
  })

  it('hides the compact outer badge for unknown or unchecked entries', () => {
    const unknownWithGeo = getIpClassificationDisplay({
      type: 'unknown',
      label: '未知',
      geolocated_country_code: 'SG',
      registered_country_code: null,
      source: 'unavailable',
    }, true)
    expect(unknownWithGeo.known).toBe(false)
    expect(unknownWithGeo.shortLabel).toBe('')
    expect(unknownWithGeo.label).toBe('未知')
    expect(unknownWithGeo.detail).toBe('定位 SG · 注册地未知')

    const unchecked = getIpClassificationDisplay(null, false)
    expect(unchecked.known).toBe(false)
    expect(unchecked.shortLabel).toBe('')
    expect(unchecked.label).toBe('尚未检测')

    const checkedWithoutField = getIpClassificationDisplay(undefined, true)
    expect(checkedWithoutField.known).toBe(false)
    expect(checkedWithoutField.label).toBe('未知')
  })
})
