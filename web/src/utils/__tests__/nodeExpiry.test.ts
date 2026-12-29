import type { NodeData } from '@/stores/nodes'
import { describe, expect, it } from 'vitest'
import {
  collectExpiringNodes,
  filterExpiringNodes,
  hasExpiringNodes,
  MAX_EXPIRED_LOOKBACK_DAYS,
  summarizeExpiringCounts,
} from '../nodeExpiry'
import { formatNodeExpiryDate } from '../nodeHelpers'

const DAY_MS = 86_400_000
const NOW_MS = new Date(2026, 5, 1, 12, 0, 0).getTime()

const baseNode: NodeData = {
  uuid: 'node-base',
  name: 'demo-base',
  cpu_name: '',
  virtualization: '',
  arch: '',
  cpu_cores: 2,
  os: 'Linux',
  kernel_version: '',
  region: 'SG',
  public_remark: '',
  mem_total: 1024,
  swap_total: 0,
  disk_total: 10240,
  weight: 10,
  price: 12,
  billing_cycle: 30,
  auto_renewal: false,
  currency: 'USD',
  expired_at: '',
  group: 'Core',
  tags: '',
  hidden: false,
  traffic_limit: 0,
  traffic_limit_type: 'sum',
  created_at: '',
  updated_at: '',
  online: true,
  time: '',
  cpu: 0,
  gpu: null,
  ram: 0,
  swap: 0,
  load: 0,
  load5: 0,
  load15: 0,
  temp: null,
  disk: 0,
  net_in: 0,
  net_out: 0,
  net_total_up: 0,
  net_total_down: 0,
  process: null,
  connections: null,
  connections_udp: null,
  uptime: 0,
}

function makeNode(overrides: Partial<NodeData>): NodeData {
  return {
    ...baseNode,
    ...overrides,
  }
}

describe('node expiry helpers', () => {
  it('skips empty, invalid, long-term, and out-of-window expiry dates', () => {
    const items = collectExpiringNodes([
      makeNode({ uuid: 'empty', name: 'demo-empty', expired_at: '' }),
      makeNode({ uuid: 'invalid', name: 'demo-invalid', expired_at: 'not-a-date' }),
      makeNode({ uuid: 'long-term', name: 'demo-long-term', expired_at: '9999-01-01T12:00:00' }),
      makeNode({ uuid: 'future', name: 'demo-future', expired_at: '2026-07-02T12:00:00' }),
      makeNode({ uuid: 'edge-30', name: 'demo-edge-30', expired_at: '2026-07-01T12:00:00' }),
    ], { nowMs: NOW_MS })

    expect(items.map(item => item.node.uuid)).toEqual(['edge-30'])
    expect(items[0]?.severity).toBe('soon')
    expect(items[0]?.countdownLabel).toBe('余 30 天')
  })

  it('classifies expired, today, critical, warning, and soon boundaries', () => {
    const items = collectExpiringNodes([
      makeNode({ uuid: 'expired-days', name: 'demo-exp-days', expired_at: '2026-05-29T12:00:00' }),
      makeNode({ uuid: 'expired-same-day', name: 'demo-exp-same', expired_at: '2026-06-01T10:00:00' }),
      makeNode({ uuid: 'expired-exact', name: 'demo-exp-exact', expired_at: '2026-06-01T12:00:00' }),
      makeNode({ uuid: 'today', name: 'demo-today', expired_at: '2026-06-01T18:00:00' }),
      makeNode({ uuid: 'crit-1', name: 'demo-crit-1', expired_at: '2026-06-02T12:00:00' }),
      makeNode({ uuid: 'crit-6', name: 'demo-crit-6', expired_at: '2026-06-07T12:00:00' }),
      makeNode({ uuid: 'warn-7', name: 'demo-warn-7', expired_at: '2026-06-08T12:00:00' }),
      makeNode({ uuid: 'warn-14', name: 'demo-warn-14', expired_at: '2026-06-15T12:00:00' }),
      makeNode({ uuid: 'soon-15', name: 'demo-soon-15', expired_at: '2026-06-16T12:00:00' }),
      makeNode({ uuid: 'soon-30', name: 'demo-soon-30', expired_at: '2026-07-01T12:00:00' }),
    ], { nowMs: NOW_MS })

    expect(items.map(({ node, days, severity, countdownLabel }) => ({
      uuid: node.uuid,
      days,
      severity,
      countdownLabel,
    }))).toEqual([
      {
        uuid: 'expired-days',
        days: -3,
        severity: 'expired',
        countdownLabel: '已过期 3 天',
      },
      {
        uuid: 'expired-same-day',
        days: 0,
        severity: 'expired',
        countdownLabel: '已过期',
      },
      {
        uuid: 'expired-exact',
        days: 0,
        severity: 'expired',
        countdownLabel: '已过期',
      },
      {
        uuid: 'today',
        days: 0,
        severity: 'critical',
        countdownLabel: '今日到期',
      },
      {
        uuid: 'crit-1',
        days: 1,
        severity: 'critical',
        countdownLabel: '余 1 天',
      },
      {
        uuid: 'crit-6',
        days: 6,
        severity: 'critical',
        countdownLabel: '余 6 天',
      },
      {
        uuid: 'warn-7',
        days: 7,
        severity: 'warning',
        countdownLabel: '余 7 天',
      },
      {
        uuid: 'warn-14',
        days: 14,
        severity: 'warning',
        countdownLabel: '余 14 天',
      },
      {
        uuid: 'soon-15',
        days: 15,
        severity: 'soon',
        countdownLabel: '余 15 天',
      },
      {
        uuid: 'soon-30',
        days: 30,
        severity: 'soon',
        countdownLabel: '余 30 天',
      },
    ])

    expect(summarizeExpiringCounts(items)).toEqual({
      total: 10,
      expired: 3,
      critical: 3,
      warning: 2,
      soon: 2,
    })
  })

  it('uses local calendar day for today and caps countdown days within the 30-day window', () => {
    const earlyMorning = new Date(2026, 5, 1, 0, 15, 0).getTime()
    const sameDayItems = collectExpiringNodes([
      makeNode({ uuid: 'same-day', name: 'demo-same-day', expired_at: '2026-06-01T23:30:00' }),
    ], { nowMs: earlyMorning })

    expect(sameDayItems[0]).toMatchObject({
      days: 0,
      severity: 'critical',
      countdownLabel: '今日到期',
      expiryDateText: '2026-06-01',
    })

    const lateNight = new Date(2026, 5, 1, 23, 30, 0).getTime()
    const nextDayItems = collectExpiringNodes([
      makeNode({ uuid: 'next-day', name: 'demo-next-day', expired_at: '2026-06-02T00:30:00' }),
    ], { nowMs: lateNight })

    expect(nextDayItems[0]).toMatchObject({
      days: 1,
      severity: 'critical',
      countdownLabel: '余 1 天',
      expiryDateText: '2026-06-02',
    })

    const nearWindowCap = new Date(lateNight + 30 * DAY_MS - 15 * 60_000).toISOString()
    const capItems = collectExpiringNodes([
      makeNode({ uuid: 'near-30', name: 'demo-near-30', expired_at: nearWindowCap }),
    ], { nowMs: lateNight })

    expect(capItems[0]).toMatchObject({
      days: 30,
      severity: 'soon',
      countdownLabel: '余 30 天',
    })
  })

  it('enforces exact diffMs boundaries for 7, 15, and 30 day windows and filters base items', () => {
    const nodes = [
      makeNode({
        uuid: 'expired',
        name: 'demo-expired',
        expired_at: new Date(NOW_MS - 2 * DAY_MS).toISOString(),
        auto_renewal: false,
      }),
      makeNode({
        uuid: 'day-5-auto',
        name: 'demo-day-5-auto',
        expired_at: new Date(NOW_MS + 5 * DAY_MS).toISOString(),
        auto_renewal: true,
      }),
      makeNode({
        uuid: 'exact-7',
        name: 'demo-exact-7',
        expired_at: new Date(NOW_MS + 7 * DAY_MS).toISOString(),
        auto_renewal: false,
      }),
      makeNode({
        uuid: 'over-7',
        name: 'demo-over-7',
        expired_at: new Date(NOW_MS + 7 * DAY_MS + 1).toISOString(),
        auto_renewal: false,
      }),
      makeNode({
        uuid: 'exact-15',
        name: 'demo-exact-15',
        expired_at: new Date(NOW_MS + 15 * DAY_MS).toISOString(),
        auto_renewal: false,
      }),
      makeNode({
        uuid: 'over-15',
        name: 'demo-over-15',
        expired_at: new Date(NOW_MS + 15 * DAY_MS + 1).toISOString(),
        auto_renewal: true,
      }),
      makeNode({
        uuid: 'exact-30',
        name: 'demo-exact-30',
        expired_at: new Date(NOW_MS + 30 * DAY_MS).toISOString(),
        auto_renewal: false,
      }),
      makeNode({
        uuid: 'over-30',
        name: 'demo-over-30',
        expired_at: new Date(NOW_MS + 30 * DAY_MS + 1).toISOString(),
        auto_renewal: false,
      }),
    ]

    const baseItems = collectExpiringNodes(nodes, { nowMs: NOW_MS })
    expect(baseItems.map(item => item.node.uuid)).toEqual([
      'expired',
      'day-5-auto',
      'exact-7',
      'over-7',
      'exact-15',
      'over-15',
      'exact-30',
    ])

    expect(collectExpiringNodes(nodes, { nowMs: NOW_MS, windowDays: 7 }).map(item => item.node.uuid)).toEqual([
      'expired',
      'day-5-auto',
      'exact-7',
    ])
    expect(filterExpiringNodes(baseItems, { windowDays: 7 }).map(item => item.node.uuid)).toEqual([
      'expired',
      'day-5-auto',
      'exact-7',
    ])
    expect(collectExpiringNodes(nodes, { nowMs: NOW_MS, windowDays: 15 }).map(item => item.node.uuid)).toEqual([
      'expired',
      'day-5-auto',
      'exact-7',
      'over-7',
      'exact-15',
    ])
    expect(filterExpiringNodes(baseItems, { windowDays: 15 }).map(item => item.node.uuid)).toEqual([
      'expired',
      'day-5-auto',
      'exact-7',
      'over-7',
      'exact-15',
    ])
    expect(filterExpiringNodes(baseItems, { windowDays: 30, manualOnly: true }).map(item => item.node.uuid)).toEqual([
      'expired',
      'exact-7',
      'over-7',
      'exact-15',
      'exact-30',
    ])
  })

  it('retains nodes expired within 30 days and excludes older historical expired nodes', () => {
    const expiredAtLimit = makeNode({
      uuid: 'expired-30',
      name: 'demo-expired-30',
      expired_at: new Date(NOW_MS - MAX_EXPIRED_LOOKBACK_DAYS * DAY_MS).toISOString(),
      auto_renewal: false,
    })
    const expiredJustOverLimit = makeNode({
      uuid: 'expired-over-30',
      name: 'demo-expired-over-30',
      expired_at: new Date(NOW_MS - MAX_EXPIRED_LOOKBACK_DAYS * DAY_MS - 1).toISOString(),
      auto_renewal: false,
    })
    const oldExpired = makeNode({
      uuid: 'expired-60',
      name: 'demo-expired-60',
      expired_at: '2026-04-02T12:00:00',
      auto_renewal: false,
    })

    const items = collectExpiringNodes([expiredAtLimit, expiredJustOverLimit, oldExpired], { nowMs: NOW_MS })
    expect(items.map(item => item.node.uuid)).toEqual(['expired-30'])
    expect(items[0]).toMatchObject({
      days: -30,
      severity: 'expired',
      countdownLabel: '已过期 30 天',
    })
    expect(filterExpiringNodes(items, { windowDays: 7, manualOnly: true }).map(item => item.node.uuid)).toEqual(['expired-30'])
    expect(hasExpiringNodes([expiredAtLimit], { nowMs: NOW_MS, windowDays: 7 })).toBe(true)
    expect(hasExpiringNodes([expiredJustOverLimit, oldExpired], { nowMs: NOW_MS })).toBe(false)
    expect(collectExpiringNodes([oldExpired], { nowMs: NOW_MS })).toEqual([])
  })

  it('sorts deterministically by expiry time, weight, then name and formats local and offset dates', () => {
    const offsetNode = makeNode({
      uuid: 'n-offset',
      name: 'demo-offset',
      weight: 1,
      expired_at: '2026-06-05T23:30:00+08:00',
    })
    const items = collectExpiringNodes([
      makeNode({
        uuid: 'n-late',
        name: 'demo-z',
        weight: 1,
        expired_at: '2026-06-06',
        expiry_estimated: true,
        price: 0,
        group: '',
      }),
      makeNode({
        uuid: 'n-same-b',
        name: 'demo-beta',
        weight: 5,
        expired_at: '2026-06-04T12:00:00',
        price: 15,
        billing_cycle: 30,
        currency: 'USD',
        group: 'Prod; Edge; Prod',
      }),
      makeNode({
        uuid: 'n-same-a',
        name: 'demo-alpha',
        weight: 5,
        expired_at: '2026-06-04T12:00:00',
        price: 99,
        billing_cycle: 365,
        currency: 'CNY',
        group: 'Core',
      }),
      makeNode({
        uuid: 'n-weight',
        name: 'demo-omega',
        weight: 2,
        expired_at: '2026-06-04T12:00:00',
      }),
    ], { nowMs: NOW_MS })

    expect(items.map(item => item.node.uuid)).toEqual([
      'n-weight',
      'n-same-a',
      'n-same-b',
      'n-late',
    ])

    expect(items[1]).toMatchObject({
      expiryDateText: '2026-06-04',
      priceText: '¥99/年',
      groupsText: 'Core',
    })
    expect(items[2]).toMatchObject({
      expiryDateText: '2026-06-04',
      priceText: '$15/月',
      groupsText: 'Prod / Edge',
    })
    expect(items[3]).toMatchObject({
      expiryDateText: '2026-06-06（推算）',
      priceText: '免费',
      groupsText: '',
    })

    const offsetItems = collectExpiringNodes([offsetNode], { nowMs: NOW_MS })
    expect(offsetItems).toHaveLength(1)
    expect(offsetItems[0]?.expiryDateText).toBe(formatNodeExpiryDate(offsetNode))
  })

  it('returns zeroed counts for an empty list', () => {
    expect(summarizeExpiringCounts([])).toEqual({
      total: 0,
      expired: 0,
      critical: 0,
      warning: 0,
      soon: 0,
    })
  })
})
