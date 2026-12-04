import type { NodeProbe } from '../rpc'
import type { NodeData } from '@/stores/nodes'
import { describe, expect, it } from 'vitest'
import { getPriceTags, selectHomeProbes } from '../nodeHelpers'
import { summarizeNodeCapacity } from '../nodeSummary'
import { getExpireStatus, getExpireText, parseTags } from '../tagHelper'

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
