import { getSessionGeneration, requireLogin } from './session'

const DEFAULT_RPC_API_BASE = '/api'
const DEFAULT_TIMEOUT_MS = 15_000
const MAX_RESPONSE_BYTES = 16 * 1024 * 1024

interface JsonRpcResponse<T> {
  jsonrpc: '2.0'
  result?: T
  error?: {
    code: number
    message: string
    data?: unknown
  }
  id: number
}

export interface NodeProbe {
  id: string
  name: string
  interval_seconds?: number
  kind: 'icmp' | 'tcp' | 'http'
  samples: number
  avg_latency_ms: number | null
  hour_loss_percent?: number | null
  loss_percent: number | null
  points: { bucket: number, time: number, latency: number | null, loss: number, samples: number, successful_samples?: number }[]
}

export interface SelectedTraffic {
  source: 'local' | 'provider'
  provider_name?: string
  status: 'ready' | 'unlimited' | 'unconfigured' | 'disabled' | 'authentication_required' | 'sync_failed' | 'no_data' | 'stale' | 'quota_missing'
  used_bytes: number | null
  limit_bytes: number | null
  up_bytes: number | null
  down_bytes: number | null
  percentage: number | null
  last_success_unix_ms: number | null
  reset_at: string | null
}

export type IpClassificationType = 'native' | 'broadcast' | 'anycast' | 'unknown'
export type IpClassificationSource = 'provider_verdict' | 'country_comparison' | 'unavailable'

export interface IpClassification {
  type: IpClassificationType
  label: string
  geolocated_country_code?: string | null
  registered_country_code?: string | null
  source?: IpClassificationSource | null
}

export interface IpScore {
  family: 4 | 6
  score: number | null
  provider: string
  updated_at_unix_ms: number | null
  classification?: IpClassification | null
}

export interface ReturnRoute {
  family: 4 | 6
  region: string
  protocol: string
  source: string
  checked_at_unix_ms: number
  address_changed: boolean
  carriers: { carrier: string, target: string, status: string, label: string }[]
}

export interface ReturnRouteCheck {
  family: 4 | 6
  state: 'pending' | 'running' | 'succeeded' | 'failed'
  error: string
  created_at_unix_ms: number
  finished_at_unix_ms: number
}

export interface PeerLatency {
  node_id: string
  name: string
  kind: 'tcp' | 'icmp' | null
  family: 4 | 6 | null
  status: 'ready' | 'pending' | 'offline' | 'stale' | 'unconfigured' | 'timeout' | 'unavailable' | 'failed'
  latency_ms: number | null
  expires_at_unix_ms: number | null
}

export interface GoogleUnlockStatus {
  status: 'normal' | 'china' | 'captcha' | 'unknown'
  region?: string | null
}

export interface UnlockServiceStatus {
  id: 'youtube' | 'netflix' | 'disney_plus' | 'chatgpt' | 'reddit' | 'tiktok' | (string & {})
  status: 'unlocked' | 'originals_only' | 'app_only' | 'china' | 'blocked' | 'unknown'
  region?: string | null
  access_type?: 'native' | 'dns' | null
}

export interface IpUnlockReport {
  family: 4 | 6
  checked_at_unix_ms: number
  address_changed: boolean
  google: GoogleUnlockStatus
  services: UnlockServiceStatus[]
}

export interface IpUnlockCheck {
  family: 4 | 6
  state: 'pending' | 'running' | 'succeeded' | 'failed'
  error: string
  created_at_unix_ms: number
  finished_at_unix_ms: number
}

export interface Client {
  peer_latency?: PeerLatency | null
  ip_unlock_checks?: IpUnlockCheck[]
  ip_unlock_capability?: 'ready' | 'unavailable' | 'upgrade_required'
  ip_unlocks?: IpUnlockReport[]
  return_route_checks?: ReturnRouteCheck[]
  return_route_capability?: 'ready' | 'unavailable' | 'upgrade_required'
  return_routes?: ReturnRoute[]
  ip_scores?: IpScore[]
  probes?: NodeProbe[]
  uuid: string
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
  traffic_limit_type: string
  traffic_source?: 'local' | 'provider'
  selected_traffic?: SelectedTraffic
  external_traffic?: {
    name: string
    status: string
    last_success_unix_ms: number
    snapshot: {
      up_bytes: number
      down_bytes: number
      used_bytes: number
      limit_bytes: number | null
      reset_at: string | null
      fetched_at_unix_ms: number
    } | null
  }
  created_at: string
  updated_at: string
}

export interface NodeStatus {
  selected_traffic?: SelectedTraffic
  client?: string
  time: string
  collected_time?: string
  clock_skew_ms?: number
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
  online: boolean
  uptime: number
}

export interface HistoryCoverage {
  requested_start_unix_ms: number
  requested_end_unix_ms: number
  actual_start_unix_ms: number | null
  actual_end_unix_ms: number | null
  source_points: number
  returned_points: number
  bucket_ms: number
  source_resolution_ms?: number
  downsampled: boolean
}

export interface StatusRecord extends Omit<NodeStatus, 'online' | 'uptime' | 'load5' | 'load15'> {
  load5?: number
  load15?: number
  ram_total: number
  swap_total: number
  disk_total: number
}

export interface HistoryResponse {
  count: number
  records: StatusRecord[]
  coverage: HistoryCoverage
}

export interface DashboardResponse {
  clients: Record<string, Client>
  statuses: Record<string, NodeStatus>
}

type ProbeTuple = [latency: number | null, loss: number, samples: number]
type WireProbe = Omit<NodeProbe, 'points'> & { points: (ProbeTuple | NodeProbe['points'][number])[] }
export type WireClient = Omit<Client, 'probes'> & { probes?: WireProbe[] }

interface CompactDashboard {
  probe_window: { start: number, width: number }
  clients: Record<string, WireClient>
  statuses: Record<string, NodeStatus>
}

export type WireDashboard = CompactDashboard | (DashboardResponse & { probe_window?: undefined })

export interface PublicInfo {
  allow_cors: boolean
  custom_body: string
  custom_head: string
  description: string
  disable_password_login: boolean
  oauth_enable: boolean
  oauth_provider: string | null
  ping_record_preserve_time: number
  private_site: boolean
  record_enabled: boolean
  record_preserve_time: number
  sitename: string
  theme: string
  theme_settings: Record<string, unknown>
}

export interface VersionInfo {
  version: string
  hash: string
}

export class RpcError extends Error {
  code: number
  data?: unknown

  constructor(code: number, message: string, data?: unknown) {
    super(message)
    this.name = 'RpcError'
    this.code = code
    this.data = data
  }
}

export class RpcClient {
  private readonly endpoint: string
  private requestId = 0

  constructor(baseUrl = `${import.meta.env.VITE_API_BASE || DEFAULT_RPC_API_BASE}/rpc2`) {
    this.endpoint = new URL(baseUrl, window.location.origin).toString()
  }

  async call<T>(
    method: string,
    params: Record<string, unknown> = {},
    signal?: AbortSignal,
  ): Promise<T> {
    const generation = getSessionGeneration()
    const controller = new AbortController()
    let timedOut = false
    const timer = window.setTimeout(() => {
      timedOut = true
      controller.abort()
    }, DEFAULT_TIMEOUT_MS)
    const cancelFromCaller = () => controller.abort()
    if (signal?.aborted)
      controller.abort()
    else
      signal?.addEventListener('abort', cancelFromCaller, { once: true })
    const id = ++this.requestId
    try {
      const response = await fetch(this.endpoint, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ jsonrpc: '2.0', method, params, id }),
        signal: controller.signal,
      })
      if (!response.ok) {
        if (response.status === 401 && !signal?.aborted)
          requireLogin(generation)
        throw new RpcError(response.status, `RPC request failed with HTTP ${response.status}`)
      }

      const declaredSize = Number(response.headers.get('content-length'))
      if (Number.isFinite(declaredSize) && declaredSize > MAX_RESPONSE_BYTES) {
        controller.abort()
        throw new RpcError(-32001, 'RPC response exceeded the client safety limit')
      }
      let text = ''
      let bytes = 0
      const reader = response.body?.getReader()
      if (reader) {
        const decoder = new TextDecoder()
        try {
          while (true) {
            const chunk = await reader.read()
            if (chunk.done)
              break
            bytes += chunk.value.byteLength
            if (bytes > MAX_RESPONSE_BYTES) {
              controller.abort()
              throw new RpcError(-32001, 'RPC response exceeded the client safety limit')
            }
            text += decoder.decode(chunk.value, { stream: true })
          }
          text += decoder.decode()
        }
        finally { reader.releaseLock() }
      }
      const payload = JSON.parse(text) as JsonRpcResponse<T>
      if (payload.id !== id || payload.jsonrpc !== '2.0')
        throw new RpcError(-32603, 'Invalid RPC response')
      if (payload.error)
        throw new RpcError(payload.error.code, payload.error.message, payload.error.data)
      if (payload.result === undefined)
        throw new RpcError(-32603, 'RPC response did not contain a result')
      return payload.result
    }
    catch (error) {
      if (error instanceof DOMException && error.name === 'AbortError') {
        throw new RpcError(
          timedOut
            ? -32000
            : -32800,
          timedOut ? 'RPC request timed out' : 'RPC request cancelled',
        )
      }
      throw error
    }
    finally {
      window.clearTimeout(timer)
      signal?.removeEventListener('abort', cancelFromCaller)
    }
  }
}

export class KomariRpc {
  private readonly client = new RpcClient()

  getClient(): RpcClient {
    return this.client
  }

  async getDashboard(params?: { uuid?: string }, signal?: AbortSignal): Promise<DashboardResponse> {
    const result = await this.client.call<WireDashboard>('common:getDashboard', {
      ...(params?.uuid
        ? { uuid: params.uuid }
        : {}),
      view: 'emerald',
    }, signal)
    if (!result.probe_window)
      return result

    const { start, width } = result.probe_window
    const clients: Record<string, Client> = {}
    for (const [uuid, client] of Object.entries(result.clients)) {
      const probes = client.probes?.map(probe => ({
        ...probe,
        points: probe.points.map((point, bucket) => {
          if (!Array.isArray(point))
            return point
          const [latency, loss, samples] = point
          return {
            bucket,
            time: start + bucket * width,
            latency,
            loss,
            samples,
          }
        }),
      }))
      clients[uuid] = { ...client, probes }
    }
    return { clients, statuses: result.statuses }
  }

  getNodes(params: { uuid: string }, signal?: AbortSignal): Promise<Client | null> {
    return this.client.call('common:getNodes', params, signal)
  }

  getNodesLatestStatus(params?: undefined, signal?: AbortSignal): Promise<Record<string, NodeStatus>>
  getNodesLatestStatus(params: { uuid: string }, signal?: AbortSignal): Promise<NodeStatus | null>
  getNodesLatestStatus(params?: { uuid: string }, signal?: AbortSignal): Promise<Record<string, NodeStatus> | NodeStatus | null> {
    return this.client.call('common:getNodesLatestStatus', { ...params, view: 'emerald' }, signal)
  }

  getNodeRecentStatus(
    uuid: string,
    limit = 150,
    signal?: AbortSignal,
  ): Promise<HistoryResponse> {
    return this.client.call<HistoryResponse>('common:getNodeRecentStatus', { uuid, limit, view: 'chart' }, signal)
  }

  getLoadRecords(
    uuid: string,
    hours: number,
    maxCount = 1_000,
    signal?: AbortSignal,
  ): Promise<HistoryResponse> {
    return this.client.call<HistoryResponse>('common:getRecords', {
      type: 'load',
      view: 'chart',
      uuid,
      hours,
      max_count: maxCount,
    }, signal)
  }

  getPublicInfo(): Promise<PublicInfo> {
    return this.client.call<PublicInfo>('common:getPublicInfo')
  }

  getBackendVersion(): Promise<VersionInfo> {
    return this.client.call<VersionInfo>('common:getBackendVersion')
  }

  close(): void {}
}

let sharedRpc: KomariRpc | null = null

export function getSharedRpc(): KomariRpc {
  sharedRpc ??= new KomariRpc()
  return sharedRpc
}

export function resetSharedRpc(): void {
  sharedRpc = null
}
