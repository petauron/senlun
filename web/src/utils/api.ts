import { getSessionGeneration, requireLogin } from './session'

const DEFAULT_API_BASE = '/api'
const DEFAULT_TIMEOUT_MS = 15_000
const MAX_RESPONSE_BYTES = 2 * 1024 * 1024
// Administration can contain up to 1000 nodes and 128 bounded assignment lists.
const MAX_ADMIN_RESPONSE_BYTES = 32 * 1024 * 1024
let csrfToken = ''

export function setCsrfToken(value: string): void {
  csrfToken = value
}

interface ApiResponse<T> {
  status: 'success' | 'error'
  message: string
  data: T
}

export interface PublicSettings {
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
  theme_settings?: Record<string, unknown> | null
}

export interface VersionInfo {
  hash: string
  version: string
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

  private async request<T>(path: string, wrapped: boolean, body?: unknown, signal?: AbortSignal): Promise<T> {
    const generation = getSessionGeneration()
    const controller = new AbortController()
    const timer = window.setTimeout(() => controller.abort(), DEFAULT_TIMEOUT_MS)
    const cancel = () => controller.abort()
    if (signal?.aborted)
      controller.abort()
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

      const maximumBytes = path === 'admin/state'
        ? MAX_ADMIN_RESPONSE_BYTES
        : MAX_RESPONSE_BYTES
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
        const failure = payload as { error?: string | { message?: string }, message?: string } | null
        const message = typeof failure?.error === 'string'
          ? failure.error
          : failure?.error?.message
        const detail = message || failure?.message
        const unreadableServerError = response.status >= 500 && !detail
        throw new ApiError(detail || `请求失败（HTTP ${response.status}）`, response.status, unreadableServerError)
      }
      if (!wrapped)
        return payload as T

      const result = payload as ApiResponse<T>
      if (result.status !== 'success')
        throw new ApiError(result.message || 'API request failed', response.status)
      return result.data
    }
    catch (error) {
      if (error instanceof DOMException && error.name === 'AbortError')
        throw new ApiError('API request timed out')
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
    return this.request<T>(path, false, undefined, signal)
  }

  post<T>(path: string, body: unknown = {}): Promise<T> {
    return this.request<T>(path, false, body)
  }

  async postThemeZip<T>(path: string, file: File): Promise<T> {
    if (file.size === 0 || file.size > 16 * 1024 * 1024)
      throw new ApiError('主题包必须是 16 MiB 以内的 ZIP 文件')
    const generation = getSessionGeneration()
    const controller = new AbortController()
    const timer = window.setTimeout(() => controller.abort(), 30_000)
    try {
      const response = await fetch(new URL(path, this.baseUrl), {
        method: 'POST',
        headers: { 'Content-Type': 'application/zip', 'X-CSRF-Token': csrfToken },
        credentials: 'same-origin',
        body: file,
        signal: controller.signal,
      })
      if (response.status === 401)
        requireLogin(generation)
      const text = await response.text()
      if (text.length > MAX_RESPONSE_BYTES)
        throw new ApiError('主题安装响应超过安全限制')
      let result: ApiResponse<T> | { error?: { message?: string } }
      try {
        result = JSON.parse(text)
      }
      catch {
        throw new ApiError('无法读取主题安装响应', response.status)
      }
      if (!response.ok || !('status' in result && result.status === 'success')) {
        throw new ApiError('error' in result
          ? result.error?.message || '主题安装失败'
          : '主题安装失败', response.status)
      }
      return result.data
    }
    catch (error) {
      if (error instanceof DOMException && error.name === 'AbortError')
        throw new ApiError('主题安装超时')
      if (error instanceof ApiError)
        throw error
      throw new ApiError(error instanceof Error
        ? error.message
        : String(error))
    }
    finally {
      window.clearTimeout(timer)
    }
  }

  getPublicSettings(signal?: AbortSignal): Promise<PublicSettings> {
    return this.request<PublicSettings>('public', true, undefined, signal)
  }

  getVersion(): Promise<VersionInfo> {
    return this.request<VersionInfo>('version', true)
  }
}

let sharedApiInstance: SenlunApi | null = null

export function getSharedApi(): SenlunApi {
  sharedApiInstance ??= new SenlunApi()
  return sharedApiInstance
}

export function resetSharedApi(): void {
  sharedApiInstance = null
}
