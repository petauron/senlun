import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useNodesStore } from '@/stores/nodes'
import { ApiError, SenlunApi, setCsrfToken } from '../api'
import { invalidateSessionRequests } from '../session'

const fetchMock = vi.fn()
const dispatchEvent = vi.fn()

beforeEach(() => {
  vi.stubGlobal('fetch', fetchMock)
  vi.stubGlobal('window', {
    location: { origin: 'https://senlun.example' },
    setTimeout,
    clearTimeout,
    dispatchEvent,
  })
  setActivePinia(createPinia())
  setCsrfToken('test-csrf')
})

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  fetchMock.mockReset()
  dispatchEvent.mockReset()
  setCsrfToken('')
})

describe('authenticated API transport', () => {
  it('shows the nested Service error message without object coercion', async () => {
    fetchMock.mockResolvedValue(new Response(JSON.stringify({
      error: { message: 'invalid node metadata' },
    }), { status: 400 }))
    await expect(new SenlunApi('/api').post('admin/nodes/test', {})).rejects.toThrow('invalid node metadata')
  })

  it('stops oversized chunked responses even without content-length', async () => {
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(2 * 1024 * 1024 + 1))
        controller.close()
      },
    })
    fetchMock.mockResolvedValue(new Response(stream))
    await expect(new SenlunApi('/api').get('public')).rejects.toThrow('safety limit')
  })

  it('preserves same-origin credentials and CSRF on a mutation', async () => {
    fetchMock.mockResolvedValue(new Response(JSON.stringify({ ok: true })))
    await new SenlunApi('/api').post('admin/settings', { private_site: true })
    expect(fetchMock).toHaveBeenCalledWith(new URL('https://senlun.example/api/admin/settings'), expect.objectContaining({
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': 'test-csrf' },
      body: JSON.stringify({ private_site: true }),
    }))
  })

  it('signals expired management authentication once without retrying', async () => {
    fetchMock.mockResolvedValue(new Response(JSON.stringify({ error: 'Unauthorized' }), { status: 401 }))
    await expect(new SenlunApi('/api').get('admin/state')).rejects.toBeInstanceOf(ApiError)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(dispatchEvent).toHaveBeenCalledTimes(1)
    expect(dispatchEvent.mock.calls[0]![0].type).toBe('senlun:auth-required')
  })

  it('keeps invalid login credentials on the login form instead of redirecting', async () => {
    fetchMock.mockResolvedValue(new Response(JSON.stringify({ error: 'Invalid credentials' }), { status: 401 }))
    await expect(new SenlunApi('/api').post('auth/login', { username: 'admin', password: 'incorrect' })).rejects.toThrow('Invalid credentials')
    expect(dispatchEvent).not.toHaveBeenCalled()
  })

  it('does not clear a newer login when an old request later returns 401', async () => {
    let resolveResponse!: (response: Response) => void
    fetchMock.mockReturnValue(new Promise<Response>((resolve) => {
      resolveResponse = resolve
    }))
    const pending = new SenlunApi('/api').get('admin/state')
    invalidateSessionRequests()
    resolveResponse(new Response(JSON.stringify({ error: 'Expired old session' }), { status: 401 }))
    await expect(pending).rejects.toBeInstanceOf(ApiError)
    expect(dispatchEvent).not.toHaveBeenCalled()
  })

  it('reads flat public settings directly without an outer envelope', async () => {
    const settings = {
      site_name: 'Senlun',
      version: '1.0.0',
      retention_hours: 168,
      agent_interval_seconds: 3,
      earth_view_mode: 'maps',
      daily_exchange_rates: false,
    }
    fetchMock.mockResolvedValue(new Response(JSON.stringify(settings)))
    await expect(new SenlunApi('/api').getPublicSettings()).resolves.toEqual(settings)
  })
})

describe('compact monitoring REST projections', () => {
  it('restores bucket times and preserves offline traffic through a status update', async () => {
    const api = new SenlunApi()
    const selected = { source: 'local', status: 'ready', used_bytes: 123 }
    const get = vi.spyOn(api, 'get').mockResolvedValue({
      probe_window: { start: 100, width: 20 },
      clients: {
        a: {
          uuid: 'a',
          probes: [
            {
              points: [
                [null, 100, 2],
                [12, 0, 4],
              ],
            },
          ],
          selected_traffic: selected,
        },
      },
      statuses: {},
    })
    const { clients, statuses } = await api.getDashboard()
    expect(get).toHaveBeenCalledWith('v1/dashboard', undefined)
    expect(clients.a?.probes?.[0]?.points).toEqual([
      {
        bucket: 0,
        time: 100,
        latency: null,
        loss: 100,
        samples: 2,
      },
      {
        bucket: 1,
        time: 120,
        latency: 12,
        loss: 0,
        samples: 4,
      },
    ])
    const store = useNodesStore()
    store.initNodes(clients, statuses)
    expect(store.nodes[0]?.selected_traffic).toEqual(selected)
    get.mockResolvedValue({
      a: { online: false },
    })
    store.updateNodeStatuses(await api.getNodesLatestStatus())
    expect(store.nodes[0]?.selected_traffic).toEqual(selected)
  })

  it('sends REST paths for scoped and bulk status reads, chart history, and public settings', async () => {
    const api = new SenlunApi()
    const get = vi.spyOn(api, 'get')
      .mockResolvedValueOnce({
        probe_window: { start: 0, width: 60_000 },
        clients: {},
        statuses: {},
      })
      .mockResolvedValue({})
    const signal = new AbortController().signal
    await api.getDashboard({ uuid: 'a' }, signal)
    await api.getNodesLatestStatus(undefined, signal)
    await api.getNodesLatestStatus({ uuid: 'a' }, signal)
    await api.getLoadRecords('a', 4, 1000, signal)
    await api.getPublicSettings(signal)
    expect(get.mock.calls).toEqual([
      ['v1/dashboard?uuid=a', signal],
      ['v1/nodes/statuses', signal],
      ['v1/nodes/a/status', signal],
      ['v1/nodes/a/records?hours=4&max_count=1000', signal],
      ['public', signal],
    ])
  })
})
