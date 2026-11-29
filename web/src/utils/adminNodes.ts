import type { ManagedNode } from './admin'
import type { NodeDangerActionKind } from './adminUncertain'
import { emojiToRegionMap } from './regionHelper'

export type NodeListFilter = 'all' | 'hidden' | 'disabled' | 'provider'

export const NODE_REGION_FILTER_ALL = 'all' as const
export const NODE_REGION_FILTER_UNASSIGNED = 'unassigned' as const
export const NODE_REGION_FILTER_PREFIX = 'region:' as const

export type NodeRegionFilter
  = | typeof NODE_REGION_FILTER_ALL
    | typeof NODE_REGION_FILTER_UNASSIGNED
    | `${typeof NODE_REGION_FILTER_PREFIX}${string}`

export interface NodeListFilterOption {
  value: NodeListFilter
  label: string
}

export interface NodeRegionMeta {
  key: string | null
  code: string
  displayCode: string
  zhName: string
  filterValue: NodeRegionFilter
}

export interface NodeRegionFilterOption {
  value: NodeRegionFilter
  label: string
  shortLabel: string
  count: number
}

const ISO_REGION_CODE_PATTERN = /^[a-z]{2}$/i
const REGIONAL_INDICATOR_FLAG_PATTERN = /^[\u{1F1E6}-\u{1F1FF}]{2}$/u
const EMOJI_TO_REGION = new Map(Object.entries(emojiToRegionMap))
const REGION_CODE_TO_ZH = new Map<string, string>(
  Object.values(emojiToRegionMap).map(info => [info.code, info.zh]),
)

export const NODE_LIST_FILTER_OPTIONS: NodeListFilterOption[] = [
  { value: 'all', label: '全部' },
  { value: 'hidden', label: '已隐藏' },
  { value: 'disabled', label: '凭据已撤销' },
  { value: 'provider', label: '服务商流量' },
]

export type NodeSelectionResolution
  = | { mode: 'empty' }
    | { mode: 'list' }
    | { mode: 'missing', requestedId: string }
    | { mode: 'removed', removedId: string }
    | { mode: 'selected', node: ManagedNode }

export interface NodeSelectionContext {
  nodes: ManagedNode[]
  queryNodeId: string | null | undefined
  pinnedNodeId?: string | null | undefined
  isDesktop: boolean
}

export interface NodeDangerActionMeta {
  action: NodeDangerActionKind
  label: string
  confirmLabel: string
  description: (nodeName: string) => string
}

export const NODE_DANGER_ACTION_ORDER: NodeDangerActionKind[] = [
  'rotate',
  'revoke',
  'reset-traffic',
  'delete',
]

export const NODE_DANGER_ACTIONS: Record<NodeDangerActionKind, NodeDangerActionMeta> = {
  'rotate': {
    action: 'rotate',
    label: '轮换 Agent 凭据',
    confirmLabel: '确认轮换凭据',
    description: nodeName => `节点「${nodeName}」的旧 Agent 凭据会立即失效。请保存新凭据并更新对应 Agent，否则节点将停止上报。`,
  },
  'revoke': {
    action: 'revoke',
    label: '撤销 Agent 凭据',
    confirmLabel: '确认撤销凭据',
    description: nodeName => `节点「${nodeName}」的对应 Agent 将立即无法继续上报；已撤销的旧节点与历史记录会保留，不会因重新注册恢复。如需重新接入，请生成一次性注册令牌注册为独立新节点。`,
  },
  'reset-traffic': {
    action: 'reset-traffic',
    label: '重置本周期流量',
    confirmLabel: '确认重置流量',
    description: nodeName => `节点「${nodeName}」的本周期本地流量累计将归零，不会重置主机的网络接口计数，也不会修改服务商外部流量。`,
  },
  'delete': {
    action: 'delete',
    label: '删除节点',
    confirmLabel: '确认删除节点',
    description: nodeName => `将永久删除节点「${nodeName}」及其配置与相关监控数据，操作无法从面板恢复。`,
  },
}

export function resolveNodeRegion(region: string | undefined | null): NodeRegionMeta {
  const trimmed = (region ?? '').trim()
  if (!trimmed) {
    return {
      key: null,
      code: '',
      displayCode: '无地区',
      zhName: '',
      filterValue: NODE_REGION_FILTER_UNASSIGNED,
    }
  }
  const emojiInfo = EMOJI_TO_REGION.get(trimmed)
  if (emojiInfo) {
    return {
      key: emojiInfo.code,
      code: emojiInfo.code,
      displayCode: emojiInfo.code,
      zhName: emojiInfo.zh,
      filterValue: `${NODE_REGION_FILTER_PREFIX}${emojiInfo.code}`,
    }
  }
  if (REGIONAL_INDICATOR_FLAG_PATTERN.test(trimmed)) {
    const code = Array.from(
      trimmed,
      char => String.fromCharCode((char.codePointAt(0) ?? 0) - 0x1F1E6 + 0x41),
    ).join('')
    return {
      key: code,
      code,
      displayCode: code,
      zhName: REGION_CODE_TO_ZH.get(code) ?? '',
      filterValue: `${NODE_REGION_FILTER_PREFIX}${code}`,
    }
  }
  if (ISO_REGION_CODE_PATTERN.test(trimmed)) {
    const upper = trimmed.toUpperCase()
    return {
      key: upper,
      code: upper,
      displayCode: upper,
      zhName: REGION_CODE_TO_ZH.get(upper) ?? '',
      filterValue: `${NODE_REGION_FILTER_PREFIX}${upper}`,
    }
  }
  const normalizedKey = trimmed.toUpperCase()
  return {
    key: normalizedKey,
    code: trimmed,
    displayCode: trimmed,
    zhName: '',
    filterValue: `${NODE_REGION_FILTER_PREFIX}${normalizedKey}`,
  }
}

export function hasNodeRegion(region: string | undefined | null): boolean {
  return resolveNodeRegion(region).key !== null
}

export function formatNodeRegionBadge(region: string | undefined | null): string {
  return resolveNodeRegion(region).displayCode
}

function formatNodeRegionLabel(displayCode: string, zhName: string): string {
  return zhName
    ? `${displayCode} · ${zhName}`
    : displayCode
}

export function matchesNodeFilter(node: ManagedNode, filter: NodeListFilter): boolean {
  if (filter === 'hidden')
    return Boolean(node.hidden)
  if (filter === 'disabled')
    return Boolean(node.disabled)
  if (filter === 'provider')
    return node.traffic_source === 'provider'
  return true
}

export function matchesNodeRegion(node: ManagedNode, regionFilter: NodeRegionFilter): boolean {
  if (regionFilter === NODE_REGION_FILTER_ALL)
    return true
  const meta = resolveNodeRegion(node.region)
  if (regionFilter === NODE_REGION_FILTER_UNASSIGNED)
    return meta.key === null
  return meta.filterValue === regionFilter
}

export function matchesNodeSearch(node: ManagedNode, rawQuery: string): boolean {
  const query = rawQuery.trim().toLowerCase()
  if (!query)
    return true
  if (node.id.toLowerCase().startsWith(query))
    return true
  const regionMeta = resolveNodeRegion(node.region)
  return [
    node.name,
    node.group,
    node.region,
    regionMeta.code,
    regionMeta.zhName,
    node.public_remark,
  ].some(field => (field ?? '').toLowerCase().includes(query))
}

export function filterManagedNodes(
  nodes: ManagedNode[],
  query: string,
  filter: NodeListFilter,
  regionFilter: NodeRegionFilter = NODE_REGION_FILTER_ALL,
): ManagedNode[] {
  return nodes.filter(node =>
    matchesNodeFilter(node, filter)
    && matchesNodeRegion(node, regionFilter)
    && matchesNodeSearch(node, query),
  )
}

export function buildNodeRegionFilterOptions(
  nodes: readonly ManagedNode[],
  query = '',
  statusFilter: NodeListFilter = 'all',
  activeRegionFilter: NodeRegionFilter = NODE_REGION_FILTER_ALL,
): NodeRegionFilterOption[] {
  const regionsByKey = new Map<string, { displayCode: string, zhName: string, filterValue: NodeRegionFilter, count: number }>()
  let hasUnassigned = activeRegionFilter === NODE_REGION_FILTER_UNASSIGNED
  let unassignedCount = 0

  for (const node of nodes) {
    const meta = resolveNodeRegion(node.region)
    if (meta.key === null) {
      hasUnassigned = true
      continue
    }
    if (!regionsByKey.has(meta.key)) {
      regionsByKey.set(meta.key, {
        displayCode: meta.displayCode,
        zhName: meta.zhName,
        filterValue: meta.filterValue,
        count: 0,
      })
    }
  }

  if (activeRegionFilter.startsWith(NODE_REGION_FILTER_PREFIX)) {
    const activeKey = activeRegionFilter.slice(NODE_REGION_FILTER_PREFIX.length)
    if (activeKey && !regionsByKey.has(activeKey)) {
      regionsByKey.set(activeKey, {
        displayCode: activeKey,
        zhName: REGION_CODE_TO_ZH.get(activeKey) ?? '',
        filterValue: activeRegionFilter,
        count: 0,
      })
    }
  }

  let scopedTotal = 0
  for (const node of nodes) {
    if (!matchesNodeFilter(node, statusFilter) || !matchesNodeSearch(node, query))
      continue
    scopedTotal++
    const meta = resolveNodeRegion(node.region)
    if (meta.key === null) {
      unassignedCount++
    }
    else {
      const entry = regionsByKey.get(meta.key)
      if (entry)
        entry.count++
    }
  }

  const sortedEntries = Array.from(regionsByKey.entries())
    .sort(([keyA], [keyB]) => keyA.localeCompare(keyB))
    .map(([, entry]) => {
      const shortLabel = formatNodeRegionLabel(entry.displayCode, entry.zhName)
      return {
        value: entry.filterValue,
        label: `${shortLabel}（${entry.count}）`,
        shortLabel,
        count: entry.count,
      }
    })

  const options: NodeRegionFilterOption[] = [
    {
      value: NODE_REGION_FILTER_ALL,
      label: '全部地区',
      shortLabel: '全部地区',
      count: scopedTotal,
    },
    ...sortedEntries,
  ]

  if (hasUnassigned) {
    options.push({
      value: NODE_REGION_FILTER_UNASSIGNED,
      label: `无地区（${unassignedCount}）`,
      shortLabel: '无地区',
      count: unassignedCount,
    })
  }

  return options
}

export function formatActiveNodeFilterCriteria(input: {
  query: string
  regionFilter: NodeRegionFilter
  statusFilter: NodeListFilter
  regionOptions: readonly NodeRegionFilterOption[]
}): string[] {
  const parts: string[] = []
  if (input.regionFilter !== NODE_REGION_FILTER_ALL) {
    const matched = input.regionOptions.find(option => option.value === input.regionFilter)
    const regionLabel = matched?.shortLabel
      ?? (input.regionFilter === NODE_REGION_FILTER_UNASSIGNED
        ? '无地区'
        : input.regionFilter.slice(NODE_REGION_FILTER_PREFIX.length))
    parts.push(`地区：${regionLabel}`)
  }
  if (input.statusFilter !== 'all') {
    const statusLabel = NODE_LIST_FILTER_OPTIONS.find(option => option.value === input.statusFilter)?.label
    if (statusLabel)
      parts.push(`状态：${statusLabel}`)
  }
  const trimmedQuery = input.query.trim()
  if (trimmedQuery)
    parts.push(`搜索：“${trimmedQuery}”`)
  return parts
}

export function formatNodePeerProbeSummary(node: ManagedNode): string {
  const probe = node.peer_probe
  if (probe?.disabled)
    return '已停用'
  const kindLabel = probe?.kind === 'icmp'
    ? 'ICMP Ping'
    : 'TCP 443'
  const familyLabel = probe?.family === 'ipv4'
    ? 'IPv4'
    : probe?.family === 'ipv6'
      ? 'IPv6'
      : '自动（优先 IPv4）'
  return `${kindLabel} · ${familyLabel}`
}

export function formatNodeQuotaSummary(node: ManagedNode): string {
  const bytes = node.traffic_limit_bytes ?? 0
  const quotaText = bytes > 0
    ? `${Number((bytes / 1024 ** 3).toFixed(2))} GiB / 周期`
    : '不限'
  return `${quotaText} · 每月 ${node.traffic_reset_day} 日 UTC 重置`
}

export function resolveNodeSelection(context: NodeSelectionContext): NodeSelectionResolution {
  const requestedId = context.queryNodeId?.trim() ?? ''
  if (requestedId) {
    const match = context.nodes.find(node => node.id === requestedId)
    if (match) {
      return {
        mode: 'selected',
        node: match,
      }
    }
    return {
      mode: 'missing',
      requestedId,
    }
  }
  const pinnedId = context.pinnedNodeId?.trim() ?? ''
  if (pinnedId) {
    const pinnedMatch = context.nodes.find(node => node.id === pinnedId)
    if (pinnedMatch) {
      return {
        mode: 'selected',
        node: pinnedMatch,
      }
    }
    return {
      mode: 'removed',
      removedId: pinnedId,
    }
  }
  if (context.nodes.length === 0)
    return { mode: 'empty' }
  if (context.isDesktop) {
    return {
      mode: 'selected',
      node: context.nodes[0]!,
    }
  }
  return { mode: 'list' }
}
