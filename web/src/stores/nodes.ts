import type { Client, NodeProbe, NodeStatus } from '@/utils/rpc'
import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import { parseNodeGroups } from '@/utils/groupHelper'

/** 流量限制类型 */
export type TrafficLimitType = 'up' | 'down' | 'min' | 'max' | 'sum'

/** 节点完整信息（合并 Client 和 Status） */
export interface NodeData {
  peer_latency?: Client['peer_latency']
  ip_unlock_checks?: Client['ip_unlock_checks']
  ip_unlock_capability?: Client['ip_unlock_capability']
  ip_unlocks?: Client['ip_unlocks']
  return_route_checks?: Client['return_route_checks']
  return_route_capability?: Client['return_route_capability']
  return_routes?: Client['return_routes']
  ip_scores?: Client['ip_scores']
  probes?: NodeProbe[]
  uuid: string
  // Client 信息
  name: string
  cpu_name: string
  virtualization: string
  arch: string
  cpu_cores: number
  os: string
  kernel_version: string
  gpu_name?: string
  ipv4?: string
  ipv6?: string
  region: string
  remark?: string
  public_remark: string
  mem_total: number
  swap_total: number
  disk_total: number
  version?: string
  weight: number
  price: number
  billing_cycle: number
  auto_renewal: boolean
  currency: string
  expired_at: string
  expiry_estimated?: boolean
  group: string
  tags: string
  hidden: boolean
  traffic_limit: number
  traffic_limit_type: TrafficLimitType
  external_traffic?: Client['external_traffic']
  selected_traffic?: Client['selected_traffic']
  created_at: string
  updated_at: string
  // Status 信息
  online: boolean
  time: string
  cpu: number
  gpu: number | null
  ram: number
  swap: number
  load: number
  load5: number
  load15: number
  temp: number | null
  disk: number
  net_in: number
  net_out: number
  net_total_up: number
  net_total_down: number
  process: number | null
  connections: number | null
  connections_udp: number | null
  uptime: number
}

/** WebSocket 连接状态 */
export type WsConnectionState = 'disconnected' | 'connecting' | 'connected' | 'reconnecting'

/** 状态数据（用于更新） */
interface StatusData {
  selected_traffic?: Client['selected_traffic']
  online: boolean
  time: string
  cpu: number
  gpu: number | null
  ram: number
  ram_total?: number
  swap: number
  swap_total?: number
  load: number
  load5: number
  load15: number
  temp: number | null
  disk: number
  disk_total?: number
  net_in: number
  net_out: number
  net_total_up: number
  net_total_down: number
  process: number | null
  connections: number | null
  connections_udp: number | null
  uptime: number
}

interface DetailState {
  uuid: string
  status: 'loading' | 'ready' | 'missing' | 'error'
}

const useNodesStore = defineStore('nodes', () => {
  // ===== 状态 =====
  const nodes = ref<NodeData[]>([])
  const homeNodeIds = ref<string[]>([])
  const dashboardReady = ref(false)
  const detailState = ref<DetailState | null>(null)
  const wsConnectionState = ref<WsConnectionState>('disconnected')
  const wsReconnectAttempts = ref<number>(0)

  // ===== 计算属性 =====
  /** 在线节点数量 */
  const onlineCount = computed(() => nodes.value.filter(n => n.online).length)

  /** 总节点数量 */
  const totalCount = computed(() => nodes.value.length)

  /** 按 UUID 索引的节点映射 */
  const nodesByUuid = computed(() => {
    const map = new Map<string, NodeData>()
    nodes.value.forEach((n) => {
      map.set(n.uuid, n)
    })
    return map
  })

  const homeNodes = computed(() => homeNodeIds.value.flatMap((uuid) => {
    const node = nodesByUuid.value.get(uuid)
    return node
      ? [node]
      : []
  }))

  const homeNodesByUuid = computed(() => {
    const members = new Map<string, NodeData>()
    for (const node of homeNodes.value)
      members.set(node.uuid, node)
    return members
  })

  /** 所有分组 */
  const groups = computed(() => {
    const groupSet = new Set<string>()
    homeNodes.value.forEach((n) => {
      parseNodeGroups(n.group).forEach(group => groupSet.add(group))
    })
    return Array.from(groupSet)
  })

  // ===== 方法 =====

  function setDetailState(state: DetailState | null): void {
    detailState.value = state
  }

  /**
   * 从 Client 对象创建节点数据
   */
  function createNodeFromClient(client: Client): NodeData {
    return {
      uuid: client.uuid,
      probes: client.probes,
      peer_latency: client.peer_latency,
      name: client.name,
      cpu_name: client.cpu_name,
      virtualization: client.virtualization,
      arch: client.arch,
      cpu_cores: client.cpu_cores,
      os: client.os,
      kernel_version: client.kernel_version,
      gpu_name: client.gpu_name,
      ip_unlock_checks: client.ip_unlock_checks,
      ip_unlock_capability: client.ip_unlock_capability,
      ip_unlocks: client.ip_unlocks,
      return_route_checks: client.return_route_checks,
      return_route_capability: client.return_route_capability,
      return_routes: client.return_routes,
      ip_scores: client.ip_scores,
      ipv4: client.ipv4,
      ipv6: client.ipv6,
      region: client.region,
      remark: client.remark,
      public_remark: client.public_remark,
      mem_total: client.mem_total,
      swap_total: client.swap_total,
      disk_total: client.disk_total,
      version: client.version,
      weight: client.weight,
      price: client.price,
      billing_cycle: client.billing_cycle,
      auto_renewal: client.auto_renewal,
      currency: client.currency,
      expired_at: client.expired_at,
      expiry_estimated: client.expiry_estimated,
      group: client.group,
      tags: client.tags,
      hidden: client.hidden,
      traffic_limit: client.traffic_limit,
      traffic_limit_type: client.traffic_limit_type as TrafficLimitType,
      external_traffic: client.external_traffic,
      selected_traffic: client.selected_traffic,
      created_at: client.created_at,
      updated_at: client.updated_at,
      // Status 默认值
      online: false,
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
  }

  /**
   * 更新节点的状态数据
   */
  function updateNodeStatus(node: NodeData, status: StatusData): NodeData {
    return {
      ...node,
      online: status.online,
      time: status.time,
      cpu: status.cpu,
      gpu: status.gpu,
      ram: status.ram,
      mem_total: status.ram_total ?? node.mem_total,
      swap: status.swap,
      swap_total: status.swap_total ?? node.swap_total,
      load: status.load,
      load5: status.load5,
      load15: status.load15,
      temp: status.temp,
      disk: status.disk,
      disk_total: status.disk_total ?? node.disk_total,
      net_in: status.net_in,
      net_out: status.net_out,
      selected_traffic: status.selected_traffic ?? node.selected_traffic,
      net_total_up: status.net_total_up,
      net_total_down: status.net_total_down,
      process: status.process,
      connections: status.connections,
      connections_udp: status.connections_udp,
      uptime: status.uptime,
    }
  }

  /**
   * 从 NodeStatus 提取状态数据
   */
  function extractStatusData(status: NodeStatus): StatusData {
    return {
      online: status.online,
      time: status.time,
      cpu: status.cpu,
      gpu: status.gpu,
      ram: status.ram,
      ram_total: status.ram_total,
      swap: status.swap,
      swap_total: status.swap_total,
      load: status.load,
      load5: status.load5,
      load15: status.load15,
      temp: status.temp,
      disk: status.disk,
      disk_total: status.disk_total,
      net_in: status.net_in,
      net_out: status.net_out,
      selected_traffic: status.selected_traffic,
      net_total_up: status.net_total_up,
      net_total_down: status.net_total_down,
      process: status.process,
      connections: status.connections,
      connections_udp: status.connections_udp,
      uptime: status.uptime,
    }
  }

  function projectedNode(client: Client, status?: NodeStatus | null): NodeData {
    const base = createNodeFromClient(client)
    return status
      ? updateNodeStatus(base, extractStatusData(status))
      : base
  }

  function upsertNode(uuid: string, client: Client | null, status: NodeStatus | null): void {
    const index = nodes.value.findIndex(node => node.uuid === uuid)
    if (client) {
      const node = projectedNode(client, status)
      if (index === -1) {
        // Keep at most one detail-only entity alongside the last home snapshot.
        nodes.value = [...homeNodes.value, node]
      }
      else {
        nodes.value[index] = node
      }
    }
    else if (index !== -1) {
      nodes.value.splice(index, 1)
    }
  }

  function clearNodeStatus(uuid: string): void {
    const index = nodes.value.findIndex(node => node.uuid === uuid)
    const node = nodes.value[index]
    if (node)
      nodes.value[index] = createNodeFromClient({ ...node, selected_traffic: undefined })
  }

  function initNodes(clients: Record<string, Client>, statuses: Record<string, NodeStatus>): void {
    nodes.value = Object.entries(clients).map(([uuid, client]) => projectedNode(client, statuses[uuid]))
    sortNodesByWeight()
    homeNodeIds.value = nodes.value.map(node => node.uuid)
    dashboardReady.value = true
  }

  /**
   * 按 weight 升序排序节点（weight 越小越靠前）
   */
  function sortNodesByWeight(): void {
    nodes.value.sort((a, b) => a.weight - b.weight)
  }

  /**
   * 更新节点状态（实时更新）
   */
  function updateNodeStatuses(statuses: Record<string, NodeStatus>): void {
    Object.entries(statuses).forEach(([uuid, status]) => {
      const index = nodes.value.findIndex(n => n.uuid === uuid)
      if (index === -1)
        return

      const node = nodes.value[index]
      if (!node)
        return

      nodes.value[index] = updateNodeStatus(node, extractStatusData(status))
    })
  }

  /**
   * 更新节点基本信息
   */
  function updateNodeClients(clients: Record<string, Client>): void {
    const newUuids = new Set(Object.keys(clients))

    // 更新现有节点信息或添加新节点
    Object.entries(clients).forEach(([uuid, client]) => {
      const index = nodes.value.findIndex(n => n.uuid === uuid)

      if (index !== -1) {
        // 更新现有节点，保留状态信息
        const currentNode = nodes.value[index]
        if (!currentNode)
          return

        const baseNode = createNodeFromClient(client)
        nodes.value[index] = updateNodeStatus(baseNode, {
          online: currentNode.online,
          time: currentNode.time,
          cpu: currentNode.cpu,
          gpu: currentNode.gpu,
          ram: currentNode.ram,
          swap: currentNode.swap,
          load: currentNode.load,
          load5: currentNode.load5,
          load15: currentNode.load15,
          temp: currentNode.temp,
          disk: currentNode.disk,
          net_in: currentNode.net_in,
          net_out: currentNode.net_out,
          selected_traffic: client.selected_traffic,
          net_total_up: currentNode.net_total_up,
          net_total_down: currentNode.net_total_down,
          process: currentNode.process,
          connections: currentNode.connections,
          connections_udp: currentNode.connections_udp,
          uptime: currentNode.uptime,
        })
      }
      else {
        // 添加新节点（不带状态）
        nodes.value.push(createNodeFromClient(client))
      }
    })

    // 移除不存在的节点
    for (let i = nodes.value.length - 1; i >= 0; i--) {
      const node = nodes.value[i]
      if (node && !newUuids.has(node.uuid)) {
        nodes.value.splice(i, 1)
      }
    }

    // 按 weight 降序排序
    sortNodesByWeight()
  }

  /**
   * 更新 WebSocket 连接状态
   */
  function updateWsState(state: WsConnectionState, attempts?: number): void {
    wsConnectionState.value = state
    if (attempts !== undefined) {
      wsReconnectAttempts.value = attempts
    }
  }

  /**
   * 清空所有节点数据
   */
  function clearNodes(): void {
    dashboardReady.value = false
    homeNodeIds.value = []
    detailState.value = null
    nodes.value = []
  }

  return {
    // 状态
    nodes,
    homeNodeIds,
    homeNodes,
    homeNodesByUuid,
    dashboardReady,
    detailState,
    wsConnectionState,
    wsReconnectAttempts,
    // 计算属性
    onlineCount,
    totalCount,
    groups,
    nodesByUuid,
    // 方法
    initNodes,
    upsertNode,
    clearNodeStatus,
    setDetailState,
    updateNodeStatuses,
    updateNodeClients,
    sortNodesByWeight,
    updateWsState,
    clearNodes,
  }
})

export { useNodesStore }
