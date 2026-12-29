import type { NodeData } from '@/stores/nodes'
import { toValidDate } from '@/utils/dateFormat'
import { parseNodeGroups } from '@/utils/groupHelper'
import { compareNodeWeight, formatNodeExpiryDate } from '@/utils/nodeHelpers'
import { formatPriceWithCycle, isExpiredTimestamp, isSameLocalCalendarDay } from '@/utils/tagHelper'

export type ExpiringSeverity = 'expired' | 'critical' | 'warning' | 'soon'
export type ExpiringWindowDays = 7 | 15 | 30

export const EXPIRING_WINDOW_OPTIONS: readonly ExpiringWindowDays[] = [7, 15, 30]
export const MAX_EXPIRING_WINDOW_DAYS: ExpiringWindowDays = 30
export const MAX_EXPIRED_LOOKBACK_DAYS = 30
export const DEFAULT_VISIBLE_EXPIRING_COUNT = 4

export interface ExpiringNodeItem {
  node: NodeData
  expiredMs: number
  diffMs: number
  days: number
  severity: ExpiringSeverity
  countdownLabel: string
  expiryDateText: string
  priceText: string
  groupsText: string
}

export interface ExpiringCounts {
  total: number
  expired: number
  critical: number
  warning: number
  soon: number
}

const DAY_MS = 86_400_000
const CRITICAL_THRESHOLD_DAYS = 7
const WARNING_THRESHOLD_DAYS = 15
const LONG_TERM_DAYS = 36500

function isWithinExpiringRange(diffMs: number, windowDays: number): boolean {
  return diffMs >= -MAX_EXPIRED_LOOKBACK_DAYS * DAY_MS
    && diffMs <= windowDays * DAY_MS
    && diffMs <= LONG_TERM_DAYS * DAY_MS
}

export function collectExpiringNodes(
  nodes: readonly NodeData[],
  options?: { nowMs?: number, windowDays?: number, manualOnly?: boolean },
): ExpiringNodeItem[] {
  const nowMs = options?.nowMs ?? Date.now()
  const nowDate = new Date(nowMs)
  const windowDays = options?.windowDays ?? MAX_EXPIRING_WINDOW_DAYS
  const manualOnly = options?.manualOnly ?? false
  const items: ExpiringNodeItem[] = []

  for (const node of nodes) {
    if (manualOnly && node.auto_renewal === true)
      continue

    const expiredDate = toValidDate(node.expired_at)
    if (!expiredDate)
      continue

    const expiredMs = expiredDate.getTime()
    const diffMs = expiredMs - nowMs

    if (!isWithinExpiringRange(diffMs, windowDays))
      continue

    let days: number
    let severity: ExpiringSeverity
    let countdownLabel: string

    if (isExpiredTimestamp(expiredMs, nowMs)) {
      if (isSameLocalCalendarDay(nowDate, expiredDate)) {
        days = 0
        countdownLabel = '已过期'
      }
      else {
        const overdue = Math.max(1, Math.floor(Math.abs(diffMs) / DAY_MS))
        days = -overdue
        countdownLabel = `已过期 ${overdue} 天`
      }
      severity = 'expired'
    }
    else if (isSameLocalCalendarDay(nowDate, expiredDate)) {
      days = 0
      severity = 'critical'
      countdownLabel = '今日到期'
    }
    else {
      const remainingDays = Math.max(1, Math.ceil(diffMs / DAY_MS))
      days = remainingDays
      countdownLabel = `余 ${remainingDays} 天`
      if (remainingDays < CRITICAL_THRESHOLD_DAYS)
        severity = 'critical'
      else if (remainingDays < WARNING_THRESHOLD_DAYS)
        severity = 'warning'
      else
        severity = 'soon'
    }

    items.push({
      node,
      expiredMs,
      diffMs,
      days,
      severity,
      countdownLabel,
      expiryDateText: formatNodeExpiryDate(node),
      priceText: formatPriceWithCycle(node.price, node.billing_cycle, node.currency),
      groupsText: parseNodeGroups(node.group).join(' / '),
    })
  }

  return items.sort((a, b) =>
    a.expiredMs - b.expiredMs
    || compareNodeWeight(a.node, b.node)
    || a.node.name.localeCompare(b.node.name),
  )
}

export function filterExpiringNodes(
  baseItems: readonly ExpiringNodeItem[],
  options: { windowDays?: number, manualOnly?: boolean } = {},
): ExpiringNodeItem[] {
  const windowDays = options.windowDays ?? MAX_EXPIRING_WINDOW_DAYS
  const manualOnly = options.manualOnly ?? false
  if (windowDays >= MAX_EXPIRING_WINDOW_DAYS && !manualOnly) {
    return baseItems.every(item => isWithinExpiringRange(item.diffMs, windowDays))
      ? [...baseItems]
      : baseItems.filter(item => isWithinExpiringRange(item.diffMs, windowDays))
  }

  return baseItems.filter((item) => {
    if (manualOnly && item.node.auto_renewal === true)
      return false
    return isWithinExpiringRange(item.diffMs, windowDays)
  })
}

export function hasExpiringNodes(
  nodes: readonly NodeData[],
  options?: { nowMs?: number, windowDays?: number },
): boolean {
  const nowMs = options?.nowMs ?? Date.now()
  const windowDays = options?.windowDays ?? MAX_EXPIRING_WINDOW_DAYS

  for (const node of nodes) {
    const expiredDate = toValidDate(node.expired_at)
    if (!expiredDate)
      continue

    const diffMs = expiredDate.getTime() - nowMs
    if (isWithinExpiringRange(diffMs, windowDays))
      return true
  }

  return false
}

export function summarizeExpiringCounts(items: readonly ExpiringNodeItem[]): ExpiringCounts {
  const counts: ExpiringCounts = {
    total: items.length,
    expired: 0,
    critical: 0,
    warning: 0,
    soon: 0,
  }
  for (const item of items)
    counts[item.severity] += 1
  return counts
}
