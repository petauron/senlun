import type { IpScore, NodeProbe, SelectedTraffic } from '../monitoring'
import type { NodeData } from '@/stores/nodes'
import { describe, expect, it } from 'vitest'
import {
  applyRefreshedIpScore,
  formatSelectedTrafficQuota,
  getCompactProbeLabel,
  getPriceTags,
  isIpScoreLookupEnabled,
  selectHomeProbes,
} from '../nodeHelpers'
import { summarizeNodeCapacity } from '../nodeSummary'
import { formatPrice, getBillingCycleText, getExpireStatus, getExpireText, getExpireTextClass, parseBillingCycleType, parseTags } from '../tagHelper'

function probe(id: string, name = id): NodeProbe {
  return {
    id,
    name,
    kind: 'tcp',
    samples: 0,
    avg_latency_ms: null,
    loss_percent: null,
    points: [],
  }
}

describe('node helpers', () => {
  it('selects up to three home probes per IP version and pads empty slots', () => {
    const v4 = [
      probe('a', '电信'),
      probe('b', '联通'),
      probe('c', '移动'),
    ]
    const v6 = [
      probe('d', '电信 IPv6'),
    ]
    expect(selectHomeProbes([
      ...v4,
      ...v6,
    ], 'ipv4')).toEqual(v4)
    expect(selectHomeProbes([
      ...v4,
      ...v6,
    ], 'ipv6')).toEqual([v6[0], null, null])
    expect(selectHomeProbes([], 'ipv4')).toEqual([null, null, null])
  })

  it('derives compact probe labels for both carrier and generic probe names', () => {
    expect(getCompactProbeLabel(probe('a', '上海电信'))).toBe('电')
    expect(getCompactProbeLabel(probe('b', '北京联通 IPv6'))).toBe('联')
    expect(getCompactProbeLabel(probe('c', '广州移动'))).toBe('移')
    expect(getCompactProbeLabel(probe('d', 'cloudflare'))).toBe('C')
    expect(getCompactProbeLabel(probe('e', '东京延迟'))).toBe('东')
    expect(getCompactProbeLabel(null)).toBe('—')
  })

  it('formats standard and custom billing cycles and prices without dead -1 branches', () => {
    expect(parseBillingCycleType(30)).toBe('monthly')
    expect(parseBillingCycleType(365)).toBe('annual')
    expect(parseBillingCycleType(14)).toBe('custom')
    expect(getBillingCycleText(14)).toBe('14 天')
    expect(formatPrice(0, 'USD')).toBe('免费')
    expect(formatPrice(12, 'USD')).toBe('$12')
    expect(getExpireTextClass('2026-08-01T12:00:00', new Date(2026, 5, 1, 12, 0, 0).getTime())).toBe('')
  })

  it('formats selected_traffic quota distinguishing unlimited, zero-limit no_data, bounded quota, and unknown', () => {
    const base: SelectedTraffic = {
      source: 'local',
      status: 'ready',
      used_bytes: 12,
      limit_bytes: 32,
      up_bytes: 4,
      down_bytes: 8,
      percentage: 37.5,
    }
    expect(formatSelectedTrafficQuota(undefined)).toBe('额度未知')
    expect(formatSelectedTrafficQuota(base)).toBe('32B')
    expect(formatSelectedTrafficQuota({
      ...base,
      status: 'unlimited',
      limit_bytes: 0,
      percentage: null,
    })).toBe('∞')
    expect(formatSelectedTrafficQuota({
      ...base,
      status: 'no_data',
      used_bytes: null,
      limit_bytes: 0,
      up_bytes: null,
      down_bytes: null,
      percentage: null,
    })).toBe('∞')
    expect(formatSelectedTrafficQuota({
      ...base,
      status: 'no_data',
      used_bytes: null,
      limit_bytes: 32,
      up_bytes: null,
      down_bytes: null,
      percentage: null,
    })).toBe('32B')
    expect(formatSelectedTrafficQuota({
      ...base,
      status: 'no_data',
      used_bytes: null,
      limit_bytes: null,
      up_bytes: null,
      down_bytes: null,
      percentage: null,
    })).toBe('额度未知')
  })

  it('guards IP score lookup enablement and drops in-flight refreshes when disabled or address changes', () => {
    const refreshed: IpScore = {
      family: 4,
      score: 91,
      provider: 'Net.Coffee',
      updated_at_unix_ms: 1_800_000_000_000,
      classification: null,
    }

    expect(isIpScoreLookupEnabled(undefined)).toBe(false)
    expect(isIpScoreLookupEnabled({ ip_scores: undefined })).toBe(false)
    expect(isIpScoreLookupEnabled({
      ip_scores: [],
    })).toBe(true)

    const enabledNode: Pick<NodeData, 'ipv4' | 'ipv6' | 'ip_scores'> = {
      ipv4: '198.51.100.10',
      ipv6: '',
      ip_scores: [
        {
          family: 6,
          score: 80,
          provider: 'Net.Coffee',
          updated_at_unix_ms: 1_799_000_000_000,
          classification: null,
        },
      ],
    }
    expect(applyRefreshedIpScore(enabledNode, 4, '198.51.100.10', refreshed)).toBe(true)
    expect(enabledNode.ip_scores).toHaveLength(2)
    expect(enabledNode.ip_scores?.find(entry => entry.family === 4)?.score).toBe(91)

    const disabledInFlightNode: Pick<NodeData, 'ipv4' | 'ipv6' | 'ip_scores'> = {
      ipv4: '198.51.100.10',
      ipv6: '',
      ip_scores: undefined,
    }
    expect(applyRefreshedIpScore(disabledInFlightNode, 4, '198.51.100.10', refreshed)).toBe(false)
    expect(disabledInFlightNode.ip_scores).toBeUndefined()

    const addressChangedNode: Pick<NodeData, 'ipv4' | 'ipv6' | 'ip_scores'> = {
      ipv4: '198.51.100.99',
      ipv6: '',
      ip_scores: [],
    }
    expect(applyRefreshedIpScore(addressChangedNode, 4, '198.51.100.10', refreshed)).toBe(false)
    expect(addressChangedNode.ip_scores).toEqual([])

    expect(applyRefreshedIpScore(undefined, 4, '198.51.100.10', refreshed)).toBe(false)
  })

  it('formats free, paid, and long-term price tags for card and list views', () => {
    const freeNode = {
      price: 0,
      billing_cycle: 30,
      currency: 'CNY',
      expired_at: '',
    } as NodeData
    expect(getPriceTags(freeNode)).toEqual([
      { text: '免费' },
    ])
    expect(getPriceTags({ ...freeNode, expired_at: '9999-01-01T00:00:00Z' })).toEqual([
      { text: '免费' },
      { text: '长期' },
    ])
    expect(getPriceTags(freeNode, 'list')).toEqual([
      { text: '免费' },
    ])
    expect(getPriceTags({ ...freeNode, price: 10 })).toEqual([
      { text: '¥10/月' },
    ])
  })

  it('treats same-day expiry as critical today and cross-midnight next-day expiry as 1 day', () => {
    const nowMs = new Date(2026, 5, 1, 12, 0, 0).getTime()
    const inTwoHours = new Date(nowMs + 2 * 3_600_000).toISOString()
    const alreadyExpired = new Date(nowMs - 1000).toISOString()
    const base = {
      price: 10,
      billing_cycle: 30,
      currency: 'CNY',
      expired_at: inTwoHours,
    } as NodeData

    expect(getExpireStatus(inTwoHours, nowMs)).toBe('critical')
    expect(getExpireText(inTwoHours, nowMs)).toBe('今日到期')
    expect(getPriceTags(base, 'card', nowMs)).toEqual([
      { text: '¥10/月' },
      { text: '今日到期', highlight: true },
    ])

    const earlyMorning = new Date(2026, 5, 1, 0, 15, 0).getTime()
    const sameDayLate = '2026-06-01T23:30:00'
    expect(getExpireStatus(sameDayLate, earlyMorning)).toBe('critical')
    expect(getExpireText(sameDayLate, earlyMorning)).toBe('今日到期')
    expect(getPriceTags({ ...base, expired_at: sameDayLate }, 'card', earlyMorning)).toEqual([
      { text: '¥10/月' },
      { text: '今日到期', highlight: true },
    ])

    const lateNight = new Date(2026, 5, 1, 23, 30, 0).getTime()
    const nextDayEarly = '2026-06-02T00:30:00'
    expect(getExpireStatus(nextDayEarly, lateNight)).toBe('critical')
    expect(getExpireText(nextDayEarly, lateNight)).toBe('1 天')
    expect(getPriceTags({ ...base, expired_at: nextDayEarly }, 'card', lateNight)).toEqual([
      { text: '¥10/月' },
      {
        text: '余 1 天',
        prefix: '余 ',
        value: '1',
        suffix: ' 天',
      },
    ])

    expect(getExpireStatus(alreadyExpired, nowMs)).toBe('expired')
    expect(getExpireText(alreadyExpired, nowMs)).toBe('已过期')
    expect(getPriceTags({ ...base, expired_at: alreadyExpired }, 'card', nowMs)).toEqual([
      { text: '¥10/月' },
      { text: '已过期', highlight: true },
    ])
  })

  it('formats list view expiry tags consistently for same-day expired, overdue, today, and future nodes', () => {
    const nowMs = new Date(2026, 5, 1, 12, 0, 0).getTime()
    const base = {
      price: 10,
      billing_cycle: 30,
      currency: 'CNY',
    } as NodeData

    expect(getPriceTags({ ...base, expired_at: '2026-06-01T10:00:00' }, 'list', nowMs)).toEqual([
      { text: '¥10/月' },
      { text: '已过期', highlight: true },
    ])
    expect(getPriceTags({ ...base, expired_at: '2026-05-29T12:00:00' }, 'list', nowMs)).toEqual([
      { text: '¥10/月' },
      { text: '-3天', highlight: true },
    ])
    expect(getPriceTags({ ...base, expired_at: '2026-06-01T18:00:00' }, 'list', nowMs)).toEqual([
      { text: '¥10/月' },
      { text: '今日到期', highlight: true },
    ])
    expect(getPriceTags({ ...base, expired_at: '2026-06-03T12:00:00' }, 'list', nowMs)).toEqual([
      { text: '¥10/月' },
      { text: '+2天', highlight: true },
    ])
  })

  it('excludes retained offline samples from current capacity usage', () => {
    expect(summarizeNodeCapacity([
      {
        online: true,
        ram: 4,
        mem_total: 16,
        disk: 20,
        disk_total: 100,
      },
      {
        online: false,
        ram: 12,
        mem_total: 32,
        disk: 80,
        disk_total: 200,
      },
    ])).toEqual({
      memory: { used: 4, total: 48 },
      disk: { used: 20, total: 300 },
    })
  })

  it('parses explicit tag colors and assigns restrained defaults while skipping empty entries', () => {
    expect(parseTags('V4<green>; CTGGIA-9929-CMI<blue>; 带宽1G<violet>').map(({ text, color }) => ({ text, color }))).toEqual([
      { text: 'V4', color: 'green' },
      { text: 'CTGGIA-9929-CMI', color: 'blue' },
      { text: '带宽1G', color: 'violet' },
    ])
    expect(parseTags(' 马来西亚 ; V4 ; ; <blue> ; 带宽1G ').map(({ text, color }) => ({ text, color }))).toEqual([
      { text: '马来西亚', color: 'gray' },
      { text: 'V4', color: 'green' },
      { text: '带宽1G', color: 'blue' },
    ])
  })
})
