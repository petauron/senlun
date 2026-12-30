export interface NodeProbe {
  id: string
  name: string
  kind: 'icmp' | 'tcp' | 'http'
  samples: number
  avg_latency_ms: number | null
  loss_percent: number | null
  points: { bucket: number, time: number, latency: number | null, loss: number, samples: number }[]
}

export interface SelectedTraffic {
  source: 'local'
  status: 'ready' | 'unlimited' | 'no_data'
  used_bytes: number | null
  limit_bytes: number | null
  up_bytes: number | null
  down_bytes: number | null
  percentage: number | null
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

export interface GoogleUnlockStatus {
  status: 'normal' | 'china' | 'captcha' | 'unknown'
  region?: string | null
}

export interface UnlockServiceStatus {
  id: 'youtube' | 'netflix' | 'disney_plus' | 'chatgpt' | 'reddit' | 'tiktok' | (string & {})
  status: 'unlocked' | 'originals_only' | 'china' | 'blocked' | 'unknown'
  region?: string | null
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
  ip_unlock_checks?: IpUnlockCheck[]
  ip_unlock_capability?: 'ready' | 'unavailable' | 'pending'
  ip_unlocks?: IpUnlockReport[]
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
  selected_traffic?: SelectedTraffic
  created_at: string
  updated_at: string
}

export interface NodeStatus {
  selected_traffic?: SelectedTraffic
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
type WireProbe = Omit<NodeProbe, 'points'> & { points: ProbeTuple[] }
export type WireClient = Omit<Client, 'probes'> & { probes?: WireProbe[] }

export interface WireDashboard {
  probe_window: { start: number, width: number }
  clients: Record<string, WireClient>
  statuses: Record<string, NodeStatus>
}
