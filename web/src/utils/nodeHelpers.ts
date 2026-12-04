import type { NodeData, TrafficLimitType } from '@/stores/nodes'
import type { NodeProbe, SelectedTraffic } from '@/utils/rpc'
import { formatDateTime } from '@/utils/helper'
import { formatPriceWithCycle, getDaysUntilExpired, getExpireStatus, getExpireTextClass } from '@/utils/tagHelper'

export interface PriceTagItem {
  text: string
  highlight?: boolean
  prefix?: string
  value?: string
  suffix?: string
}

export function compareNodeWeight(a: { weight: number }, b: { weight: number }): number {
  return a.weight - b.weight
}

export function compareNodeAvailability(a: { online?: boolean }, b: { online?: boolean }): number {
  return Number(b.online === true) - Number(a.online === true)
}

export function hasRegion(region: string | null | undefined): boolean {
  return Boolean(region?.trim())
}

export function calculateTrafficUsed(upload: number, download: number, type: TrafficLimitType): number {
  switch (type) {
    case 'up': return upload
    case 'down': return download
    case 'min': return Math.min(upload, download)
    case 'max': return Math.max(upload, download)
    case 'sum':
    default: return upload + download
  }
}

export function getTrafficUsed(node: NodeData): number {
  const { net_total_up = 0, net_total_down = 0, traffic_limit_type } = node
  return calculateTrafficUsed(net_total_up, net_total_down, traffic_limit_type)
}

export function trafficSourceLabel(selection: SelectedTraffic | undefined): string {
  if (!selection)
    return '流量来源不可用'
  return '本地流量'
}

export function trafficSelectionMessage(selection: SelectedTraffic | undefined): string {
  if (!selection)
    return '用量不可判定'
  const labels: Record<SelectedTraffic['status'], string> = {
    ready: '',
    unlimited: '本地未设额度',
    no_data: '尚无本周期本地采样',
  }
  return labels[selection.status]
}

export function trafficSelectionDetails(selection: SelectedTraffic | undefined): string {
  const details = [
    trafficSourceLabel(selection),
    trafficSelectionMessage(selection),
  ].filter(Boolean)
  return details.join(' · ')
}

export function formatNodeExpiryDate(node: NodeData): string {
  if (!node.expired_at || !Number.isFinite(Date.parse(node.expired_at)))
    return ''
  const date = formatDateTime(node.expired_at, 'YYYY-MM-DD')
  return node.expiry_estimated
    ? `${date}（推算）`
    : date
}

export function getPriceTags(node: NodeData, view: 'card' | 'list' = 'card', nowMs = Date.now()): PriceTagItem[] {
  const tags: PriceTagItem[] = []
  const priceText = formatPriceWithCycle(node.price, node.billing_cycle, node.currency)
  tags.push({ text: priceText })
  if (!node.expired_at || !Number.isFinite(Date.parse(node.expired_at)))
    return tags
  const days = getDaysUntilExpired(node.expired_at, nowMs)
  const status = getExpireStatus(node.expired_at, nowMs)
  if (status === 'expired') {
    tags.push({
      text: view === 'list' && days < 0
        ? `${days}天`
        : '已过期',
      highlight: true,
    })
  }
  else if (status === 'long_term') {
    tags.push({ text: '长期' })
  }
  else if (days <= 0) {
    tags.push({ text: '今日到期', highlight: true })
  }
  else if (view === 'list') {
    tags.push({ text: `+${days}天`, highlight: true })
  }
  else {
    tags.push({
      text: `余 ${days} 天`,
      prefix: '余 ',
      value: String(days),
      suffix: ' 天',
    })
  }
  return tags
}

export function getRemainingTimeTagClass(node: NodeData, nowMs = Date.now()): string {
  if (!node.expired_at || !Number.isFinite(Date.parse(node.expired_at)))
    return ''
  return getExpireTextClass(node.expired_at, nowMs)
}

export function formatOfflineTime(node: NodeData): string {
  return formatDateTime(node.time)
}

export function getMemPercentage(node: NodeData): number {
  return (node.ram ?? 0) / (node.mem_total || 1) * 100
}

export function getDiskPercentage(node: NodeData): number {
  return (node.disk ?? 0) / (node.disk_total || 1) * 100
}

const probeToneDefaults = [
  '#5EEAA6',
  '#47B592',
  '#A3E635',
  '#FACC15',
  '#F43F5E',
] as const

export function getProbeToneColor(metric: 'latency' | 'loss', value: number | null): string | undefined {
  if (value === null)
    return undefined
  const limits = metric === 'latency'
    ? [60, 100, 160, 200]
    : [1, 3, 6, 9]
  const index = limits.findIndex(limit => value <= limit)
  const tone = index < 0
    ? 4
    : index
  return probeToneDefaults[tone]!
}

const ipv6ProbeName = /\b(?:ipv6|v6)\b/i

export function isIPv6Probe(name: string): boolean {
  return ipv6ProbeName.test(name)
}

export function selectHomeProbes(probes: NodeProbe[], ipVersion: 'ipv4' | 'ipv6' = 'ipv4'): Array<NodeProbe | null> {
  const matching = probes.filter(task => isIPv6Probe(task.name) === (ipVersion === 'ipv6'))
  return Array.from({ length: 3 }, (_, index) => matching[index] ?? null)
}
