import type { Client, DashboardResponse, HistoryResponse, NodeStatus, WireDashboard } from './monitoring'
import { getSessionGeneration, requireLogin } from './session'

const DEFAULT_API_BASE = '/api'
const DEFAULT_TIMEOUT_MS = 15_000
const MAX_RESPONSE_BYTES = 2 * 1024 * 1024
const MAX_MONITORING_RESPONSE_BYTES = 16 * 1024 * 1024
// Administration can contain up to 1000 nodes and 128 bounded assignment lists.
const MAX_ADMIN_RESPONSE_BYTES = 32 * 1024 * 1024
let csrfToken = ''

export function setCsrfToken(value: string): void {
  csrfToken = value
}

export type EarthViewMode = 'maps' | 'cards' | 'hide'

export interface PublicSettings {
  site_name: string
  version?: string
  retention_hours: number
  agent_interval_seconds?: number
  earth_view_mode?: EarthViewMode
  daily_exchange_rates?: boolean
}

export class ApiError extends Error {
  readonly statusCode?: number
  readonly unreadable: boolean

  constructor(message: string, statusCode?: number, unreadable = false) {
    super(message)
    this.name = 'ApiError'
    this.statusCode = statusCode
    this.unreadable = unreadable
  }
}

export class SenlunApi {
  private readonly baseUrl: URL

  constructor(baseUrl = import.meta.env.VITE_API_BASE || DEFAULT_API_BASE) {
    this.baseUrl = new URL(baseUrl.endsWith('/')
      ? baseUrl
      : `${baseUrl}/`, window.location.origin)
    if (this.baseUrl.origin !== window.location.origin)
      throw new ApiError('Senlun Web API must be served from the same origin')
  }

  private maxBytesFor(path: string): number {
    if (path === 'admin/state')
      return MAX_ADMIN_RESPONSE_BYTES
    if (path.startsWith('v1/dashboard') || path.startsWith('v1/nodes/'))
      return MAX_MONITORING_RESPONSE_BYTES
    return MAX_RESPONSE_BYTES
  }

  private async request<T>(path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
    const generation = getSessionGeneration()
    const controller = new AbortController()
    let timedOut = false
    const timer = window.setTimeout(() => {
      timedOut = true
      controller.abort()
    }, DEFAULT_TIMEOUT_MS)
    const cancel = () => controller.abort()
    if (signal?.aborted)
      controller.abort()
    else
      signal?.addEventListener('abort', cancel, { once: true })
    try {
      const response = await fetch(new URL(path, this.baseUrl), {
        cache: 'no-store',
        method: body === undefined
          ? 'GET'
          : 'POST',
        headers: body === undefined
          ? undefined
          : { 'Content-Type': 'application/json', 'X-CSRF-Token': csrfToken },
        body: body === undefined
          ? undefined
          : JSON.stringify(body),
        credentials: 'same-origin',
        signal: controller.signal,
      })

      const maximumBytes = this.maxBytesFor(path)
      const contentLength = Number(response.headers.get('content-length'))
      if (Number.isFinite(contentLength) && contentLength > maximumBytes) {
        controller.abort()
        throw new ApiError('API response exceeded the client safety limit')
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
            if (bytes > maximumBytes) {
              controller.abort()
              throw new ApiError('API response exceeded the client safety limit')
            }
            text += decoder.decode(chunk.value, { stream: true })
          }
          text += decoder.decode()
        }
        finally { reader.releaseLock() }
      }

      let payload: unknown
      try {
        payload = text
          ? JSON.parse(text)
          : null
      }
      catch {
        throw new ApiError(`服务返回了无法读取的响应（HTTP ${response.status}）`, response.status, true)
      }
      if (!response.ok) {
        if (response.status === 401 && !signal?.aborted && !path.startsWith('auth/'))
          requireLogin(generation)
        const failure = payload as { error?: string | { message?: string } } | null
        const detail = typeof failure?.error === 'string'
          ? failure.error
          : failure?.error?.message
        const unreadableServerError = response.status >= 500 && !detail
        throw new ApiError(detail || `请求失败（HTTP ${response.status}）`, response.status, unreadableServerError)
      }
      return payload as T
    }
    catch (error) {
      if (error instanceof DOMException && error.name === 'AbortError')
        throw new ApiError(timedOut ? 'API request timed out' : 'API request cancelled')
      if (error instanceof ApiError)
        throw error
      throw new ApiError(error instanceof Error
        ? error.message
        : String(error))
    }
    finally {
      window.clearTimeout(timer)
      signal?.removeEventListener('abort', cancel)
    }
  }

  get<T>(path: string, signal?: AbortSignal): Promise<T> {
    return this.request<T>(path, undefined, signal)
  }

  post<T>(path: string, body: unknown = {}): Promise<T> {
    return this.request<T>(path, body)
  }

  getPublicSettings(signal?: AbortSignal): Promise<PublicSettings> {
    return this.get<PublicSettings>('public', signal)
  }

  async getDashboard(params?: { uuid?: string }, signal?: AbortSignal): Promise<DashboardResponse> {
    const path = params?.uuid
      ? `v1/dashboard?uuid=${encodeURIComponent(params.uuid)}`
      : 'v1/dashboard'
    const result = await this.get<WireDashboard>(path, signal)
    const { start, width } = result.probe_window
    const clients: Record<string, Client> = {}
    for (const [uuid, client] of Object.entries(result.clients)) {
      const probes = client.probes?.map(probe => ({
        ...probe,
        points: probe.points.map(([latency, loss, samples], bucket) => ({
          bucket,
          time: start + bucket * width,
          latency,
          loss,
          samples,
        })),
      }))
      clients[uuid] = { ...client, probes }
    }
    return { clients, statuses: result.statuses }
  }

  getNodesLatestStatus(params?: undefined, signal?: AbortSignal): Promise<Record<string, NodeStatus>>
  getNodesLatestStatus(params: { uuid: string }, signal?: AbortSignal): Promise<NodeStatus | null>
  getNodesLatestStatus(params?: { uuid: string }, signal?: AbortSignal): Promise<Record<string, NodeStatus> | NodeStatus | null> {
    const path = params?.uuid
      ? `v1/nodes/${encodeURIComponent(params.uuid)}/status`
      : 'v1/nodes/statuses'
    return this.get(path, signal)
  }

  getLoadRecords(
    uuid: string,
    hours: number,
    maxCount = 1_000,
    signal?: AbortSignal,
  ): Promise<HistoryResponse> {
    const params = new URLSearchParams({
      hours: String(hours),
      max_count: String(maxCount),
    })
    return this.get<HistoryResponse>(`v1/nodes/${encodeURIComponent(uuid)}/records?${params}`, signal)
  }
}

let sharedApiInstance: SenlunApi | null = null

export function getSharedApi(): SenlunApi {
  sharedApiInstance ??= new SenlunApi()
  return sharedApiInstance
}
