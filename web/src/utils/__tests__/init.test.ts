import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { reactive } from 'vue'
import { useNodesStore } from '@/stores/nodes'
import { ApiError } from '../api'
import { destroyInitManager, getInitManager, initApp, syncDashboardRoute } from '../init'
import { RpcError } from '../rpc'

const mocks = vi.hoisted(() => ({
  getDashboard: vi.fn(),
  getNodes: vi.fn(),
  getNodesLatestStatus: vi.fn(),
  getPublicSettings: vi.fn(),
  close: vi.fn(),
  app: { publicSettings: null as null | { theme_settings: { dataUpdateInterval: number } }, connectionError: false, loading: true },
}))

const auth = reactive({ loggedIn: true, epoch: 0 })

vi.mock('@/stores/app', () => ({
  useAppStore: () => mocks.app,
}))
vi.mock('@/stores/auth', () => ({
  useAuthStore: () => auth,
}))
vi.mock('@/utils/api', async importOriginal => ({
  ...await importOriginal<typeof import('../api')>(),
  getSharedApi: () => ({ getPublicSettings: mocks.getPublicSettings }),
}))
vi.mock('@/utils/rpc', () => ({
  RpcError: class RpcError extends Error {
    constructor(public code: number, message: string) {
      super(message)
    }
  },
  getSharedRpc: () => ({
    getDashboard: mocks.getDashboard,
    getNodes: mocks.getNodes,
    getNodesLatestStatus: mocks.getNodesLatestStatus,
    close: mocks.close,
  }),
}))

class FakeDocument extends EventTarget {
  visibilityState: 'visible' | 'hidden' = 'visible'
  setVisible(visible: boolean): void {
    this.visibilityState = visible ? 'visible' : 'hidden'
    this.dispatchEvent(new Event('visibilitychange'))
  }
}
let page: FakeDocument

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason: unknown) => void
  const promise = new Promise<T>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

beforeEach(() => {
  vi.useFakeTimers()
  setActivePinia(createPinia())
  auth.loggedIn = true
  auth.epoch = 0
  page = new FakeDocument()
  vi.stubGlobal('document', page)
  mocks.getDashboard.mockReset().mockResolvedValue({ clients: {}, statuses: {} })
  mocks.getNodes.mockReset().mockResolvedValue(null)
  mocks.getNodesLatestStatus.mockReset().mockResolvedValue({})
  mocks.getPublicSettings.mockReset().mockResolvedValue({ theme_settings: {} })
  mocks.close.mockReset()
  mocks.app.publicSettings = null
  mocks.app.connectionError = false
  mocks.app.loading = true
})

afterEach(() => {
  destroyInitManager()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('dashboard polling', () => {
  it('loads settings and a dashboard, then replaces every tenth status poll with a dashboard', async () => {
    await initApp()
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(1)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(2999)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(26_999)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(9)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(9)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(1)
  })

  it.each([30, 60])('polls only full dashboards at a configured %i second interval', async (seconds) => {
    mocks.getPublicSettings.mockResolvedValue({
      theme_settings: { dataUpdateInterval: seconds },
    })
    await initApp()
    await vi.advanceTimersByTimeAsync(seconds * 1000 - 1)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(seconds * 1000 + 1)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
  })

  it.each(['local', 'provider'])('updates live %s traffic and offline state while external usage waits for the dashboard', async (source) => {
    const client = {
      uuid: 'a',
      external_traffic: {
        snapshot: { used_bytes: 4 },
      },
    }
    const initial = {
      online: true,
      cpu: 12,
      selected_traffic: { source, used_bytes: 4 },
    }
    const latest = {
      online: false,
      cpu: 0,
      selected_traffic: { source, used_bytes: 8 },
    }
    mocks.getDashboard.mockResolvedValueOnce({
      clients: { a: client },
      statuses: { a: initial },
    })
    mocks.getDashboard.mockResolvedValue({
      clients: {
        a: {
          ...client,
          external_traffic: {
            snapshot: { used_bytes: 10 },
          },
        },
      },
      statuses: { a: latest },
    })
    mocks.getNodesLatestStatus.mockResolvedValue({ a: latest })
    const store = useNodesStore()
    await initApp()
    expect(store.nodesByUuid.get('a')).toMatchObject(initial)
    await vi.advanceTimersByTimeAsync(3000)
    expect(store.nodesByUuid.get('a')).toMatchObject({
      ...client,
      ...latest,
    })
    await vi.advanceTimersByTimeAsync(27_000)
    expect(store.nodesByUuid.get('a')?.external_traffic?.snapshot?.used_bytes).toBe(10)
  })

  it('updates capacities with fast samples and retains the last total only when absent', async () => {
    mocks.getDashboard.mockResolvedValue({
      clients: {
        a: {
          uuid: 'a',
          mem_total: 16,
          swap_total: 4,
          disk_total: 64,
        },
      },
      statuses: {
        a: { ram: 8, swap: 1, disk: 32 },
      },
    })
    const store = useNodesStore()
    await initApp()
    const node = () => store.homeNodesByUuid.get('a')
    expect(node()).toMatchObject({ mem_total: 16, swap_total: 4, disk_total: 64 })

    mocks.getNodesLatestStatus.mockResolvedValueOnce({
      a: {
        ram: 10,
        ram_total: 32,
        swap: 0,
        swap_total: 0,
        disk: 12,
        disk_total: 24,
      },
    })
    await vi.advanceTimersByTimeAsync(3000)
    expect(node()).toMatchObject({
      ram: 10,
      mem_total: 32,
      swap: 0,
      swap_total: 0,
      disk: 12,
      disk_total: 24,
    })

    mocks.getNodesLatestStatus.mockResolvedValueOnce({
      a: {
        ram: 9,
        ram_total: null,
        swap: 0,
        disk: 11,
      },
    })
    await vi.advanceTimersByTimeAsync(3000)
    expect(node()).toMatchObject({
      ram: 9,
      mem_total: 32,
      swap: 0,
      swap_total: 0,
      disk: 11,
      disk_total: 24,
    })
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
  })

  it('compares against dashboard status keys even when a client has no snapshot', async () => {
    mocks.getDashboard.mockResolvedValue({
      clients: {
        a: { uuid: 'a' },
      },
      statuses: {},
    })
    await initApp()
    await vi.advanceTimersByTimeAsync(9000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(3)
  })

  it('clears missing home samples before reconciliation and keeps them cleared on failure', async () => {
    const store = useNodesStore()
    const initial = {
      online: true,
      net_in: 30,
      net_out: 40,
      selected_traffic: { used_bytes: 8 },
    }
    const latest = { online: true, net_in: 10, net_out: 20 }
    mocks.getDashboard.mockResolvedValueOnce({
      clients: {
        b: { uuid: 'b', weight: 1 },
        a: { uuid: 'a', weight: 2 },
      },
      statuses: { a: initial, b: initial },
    })
    await initApp()
    expect(store.homeNodesByUuid.get('b')).toMatchObject(initial)
    const pending = deferred<object>()
    mocks.getNodesLatestStatus.mockResolvedValueOnce({ a: latest })
    mocks.getDashboard.mockReturnValueOnce(pending.promise)
    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    const cleared = {
      online: false,
      net_in: 0,
      net_out: 0,
      selected_traffic: undefined,
    }
    expect(store.homeNodesByUuid.get('b')).toMatchObject(cleared)
    expect(store.homeNodesByUuid.get('a')).toMatchObject(latest)
    expect(store.homeNodeIds).toEqual(['b', 'a'])

    pending.reject(new Error('dashboard unavailable'))
    await vi.advanceTimersByTimeAsync(0)
    expect(mocks.app.connectionError).toBe(true)
    expect(store.homeNodesByUuid.get('b')).toMatchObject(cleared)
    expect(store.homeNodesByUuid.get('a')).toMatchObject(latest)
  })

  it.each([
    [
      [],
      ['a'],
    ],
    [
      ['a'],
      [],
    ],
    [
      ['a'],
      ['b'],
    ],
  ])('immediately reconciles status membership from %j to %j', async (before, after) => {
    const statuses = (keys: string[]) => Object.fromEntries(keys.map(key => [
      key,
      { online: true },
    ]))
    mocks.getDashboard.mockResolvedValueOnce({
      clients: {},
      statuses: statuses(before),
    })
    mocks.getDashboard.mockResolvedValue({
      clients: {},
      statuses: statuses(after),
    })
    mocks.getNodesLatestStatus.mockResolvedValue(statuses(after))
    await initApp()
    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(2)
  })

  const firstId = '00000001-0000-0000-0000-000000000000'
  const secondId = '00000002-0000-0000-0000-000000000000'

  function snapshot(uuid: string, name = 'current', sampled = true) {
    const client = { uuid, name, weight: 1 }
    const status = { online: true, cpu: 10 }
    return {
      clients: { [uuid]: client },
      statuses: sampled
        ? { [uuid]: status }
        : {},
    }
  }

  it('reads only the requested detail from an older unfiltered dashboard and preserves home membership', async () => {
    const store = useNodesStore()
    mocks.getDashboard.mockResolvedValueOnce(snapshot(secondId, 'other'))
    await syncDashboardRoute('home')
    const other = store.nodesByUuid.get(secondId)
    const detail = snapshot(firstId)
    mocks.getDashboard.mockResolvedValue({
      clients: {
        ...detail.clients,
        [secondId]: { uuid: secondId, name: 'ignore' },
      },
      statuses: {
        ...detail.statuses,
        [secondId]: { cpu: 99 },
      },
    })
    await syncDashboardRoute('instance-detail', firstId)
    expect(mocks.getDashboard).toHaveBeenLastCalledWith({ uuid: firstId }, expect.any(AbortSignal))
    expect(store.nodesByUuid.get(firstId)).toMatchObject({ name: 'current', cpu: 10 })
    expect(store.detailState).toEqual({ uuid: firstId, status: 'ready' })
    expect(store.homeNodeIds).toEqual([secondId])
    expect(store.nodesByUuid.get(secondId)).toBe(other)
    mocks.getNodesLatestStatus.mockResolvedValue({ online: false, cpu: 0 })
    await vi.advanceTimersByTimeAsync(27_000)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(9)
    expect(mocks.getNodesLatestStatus).toHaveBeenLastCalledWith({ uuid: firstId }, expect.any(AbortSignal))
    expect(store.nodesByUuid.get(firstId)).toMatchObject({ online: false, cpu: 0 })
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
    expect(mocks.getNodes).not.toHaveBeenCalled()
  })

  it('rebuilds equal-weight home membership in response order after direct detail', async () => {
    const store = useNodesStore()
    mocks.getDashboard.mockResolvedValueOnce(snapshot(secondId))
    await syncDashboardRoute('instance-detail', secondId)
    expect(store.dashboardReady).toBe(false)
    expect(store.homeNodes).toEqual([])
    const pending = deferred<object>()
    mocks.getDashboard.mockReturnValueOnce(pending.promise)
    const home = syncDashboardRoute('home')
    expect(store.dashboardReady).toBe(false)
    expect(store.homeNodes).toEqual([])
    const lighter = '00000003-0000-0000-0000-000000000000'
    pending.resolve({
      clients: {
        ...snapshot(firstId).clients,
        ...snapshot(secondId).clients,
        [lighter]: { uuid: lighter, weight: -1 },
      },
      statuses: {},
    })
    await home
    expect(store.dashboardReady).toBe(true)
    expect(store.homeNodeIds).toEqual([lighter, firstId, secondId])
    expect(store.homeNodes[2]).toBe(store.nodesByUuid.get(secondId))
    store.clearNodes()
    expect(store.dashboardReady).toBe(false)
    expect(store.homeNodeIds).toEqual([])
    expect(store.detailState).toBeNull()
  })

  it.each([false, true])('immediately starts the next target and rejects obsolete replies (return to A: %s)', async (returnToA) => {
    const store = useNodesStore()
    const pending = deferred<object>()
    mocks.getDashboard.mockReturnValueOnce(pending.promise)
    const first = syncDashboardRoute('instance-detail', firstId)
    const oldSignal = mocks.getDashboard.mock.calls[0]?.[1] as AbortSignal
    expect(store.detailState).toEqual({ uuid: firstId, status: 'loading' })
    mocks.getDashboard.mockResolvedValueOnce(snapshot(secondId))
    await syncDashboardRoute('instance-detail', secondId)
    expect(oldSignal.aborted).toBe(true)
    if (returnToA) {
      mocks.getDashboard.mockResolvedValueOnce(snapshot(firstId))
      await syncDashboardRoute('instance-detail', firstId)
    }
    pending.resolve(snapshot(firstId, 'obsolete'))
    await first
    const uuid = returnToA ? firstId : secondId
    expect(store.detailState).toEqual({ uuid, status: 'ready' })
    expect(store.nodesByUuid.get(uuid)?.name).toBe('current')
    expect(store.nodesByUuid.has(firstId)).toBe(returnToA)
    expect(vi.getTimerCount()).toBe(1)
  })

  it('coalesces explicit refreshes during a status read and starts a new detail interval on navigation', async () => {
    mocks.getDashboard.mockResolvedValueOnce(snapshot(firstId))
    await syncDashboardRoute('instance-detail', firstId)
    mocks.getNodesLatestStatus.mockResolvedValue({ cpu: 5 })
    await vi.advanceTimersByTimeAsync(24_000)
    const pending = deferred<object>()
    mocks.getNodesLatestStatus.mockReturnValueOnce(pending.promise)
    await vi.advanceTimersByTimeAsync(3000)
    mocks.getDashboard.mockResolvedValueOnce(snapshot(firstId))
    const refresh = getInitManager()?.requestFullRefresh()
    const sameRefresh = getInitManager()?.requestFullRefresh()
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    pending.resolve({ cpu: 6 })
    await Promise.all([refresh, sameRefresh])
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)

    mocks.getDashboard.mockResolvedValue(snapshot(secondId))
    await syncDashboardRoute('instance-detail', secondId)
    await vi.advanceTimersByTimeAsync(29_999)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
    expect(mocks.getNodesLatestStatus).toHaveBeenLastCalledWith({ uuid: secondId }, expect.any(AbortSignal))
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(4)
    expect(mocks.getDashboard).toHaveBeenLastCalledWith({ uuid: secondId }, expect.any(AbortSignal))
  })

  it.each(['no sample', 'deleted', 'read error'])('clears a vanished sample and verifies %s with a single scoped read', async (outcome) => {
    const store = useNodesStore()
    mocks.getDashboard.mockResolvedValueOnce(snapshot(firstId))
    await syncDashboardRoute('instance-detail', firstId)
    const pending = deferred<object>()
    mocks.getNodesLatestStatus.mockResolvedValue(null)
    mocks.getDashboard.mockReturnValueOnce(pending.promise)
    await vi.advanceTimersByTimeAsync(3000)
    expect(store.nodesByUuid.get(firstId)).toMatchObject({ online: false, cpu: 0, time: '' })
    const retry = getInitManager()?.requestFullRefresh()
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(mocks.getDashboard).toHaveBeenLastCalledWith({ uuid: firstId }, expect.any(AbortSignal))
    if (outcome === 'read error')
      pending.reject(new Error('read failed'))
    else if (outcome === 'deleted')
      pending.resolve({ clients: {}, statuses: {} })
    else
      pending.resolve(snapshot(firstId, 'waiting', false))
    await retry
    expect(store.nodesByUuid.has(firstId)).toBe(outcome !== 'deleted')
    const expected = outcome === 'deleted'
      ? 'missing'
      : 'ready'
    expect(store.detailState?.status).toBe(expected)
    expect(mocks.app.connectionError).toBe(outcome === 'read error')
    mocks.getNodesLatestStatus.mockResolvedValue({ online: true, cpu: 20 })
    mocks.getDashboard.mockResolvedValueOnce(snapshot(firstId))
    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
    const statusReads = outcome === 'read error'
      ? 1
      : 2
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(statusReads)
    await vi.advanceTimersByTimeAsync(3000)
    expect(store.nodesByUuid.get(firstId)?.cpu).toBe(20)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
  })

  it('uses scoped status polls while waiting for a first sample and refreshes once when it arrives', async () => {
    const store = useNodesStore()
    mocks.getDashboard.mockResolvedValue(snapshot(firstId, 'waiting', false))
    mocks.getNodesLatestStatus.mockResolvedValue(null)
    await syncDashboardRoute('instance-detail', firstId)
    expect(store.detailState).toEqual({ uuid: firstId, status: 'ready' })
    await vi.advanceTimersByTimeAsync(27_000)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(9)
    for (const [params] of mocks.getNodesLatestStatus.mock.calls)
      expect(params).toEqual({ uuid: firstId })
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(store.nodesByUuid.get(firstId)?.online).toBe(false)

    const pending = deferred<object>()
    mocks.getNodesLatestStatus.mockResolvedValue({ online: true, cpu: 20 })
    mocks.getDashboard.mockReturnValueOnce(pending.promise)
    await vi.advanceTimersByTimeAsync(3000)
    expect(store.nodesByUuid.get(firstId)).toMatchObject({ online: true, cpu: 20, name: 'waiting' })
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
    expect(mocks.getDashboard).toHaveBeenLastCalledWith({ uuid: firstId }, expect.any(AbortSignal))
    pending.resolve(snapshot(firstId, 'sampled'))
    await vi.advanceTimersByTimeAsync(0)
    expect(store.nodesByUuid.get(firstId)?.name).toBe('sampled')
    await vi.advanceTimersByTimeAsync(3000)
    expect(store.nodesByUuid.get(firstId)).toMatchObject({ online: true, cpu: 20, name: 'sampled' })
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
  })

  it('marks a failed uncached read as retryable and removes a guest-hidden unsampled client', async () => {
    auth.loggedIn = false
    const store = useNodesStore()
    mocks.getDashboard.mockRejectedValueOnce(new Error('unavailable'))
    await syncDashboardRoute('instance-detail', firstId)
    expect(store.detailState).toEqual({ uuid: firstId, status: 'error' })
    mocks.getDashboard.mockResolvedValueOnce(snapshot(firstId, 'waiting', false))
    const retry = getInitManager()?.requestFullRefresh()
    expect(store.detailState?.status).toBe('loading')
    await retry
    expect(store.detailState?.status).toBe('ready')
    mocks.getDashboard.mockResolvedValueOnce({
      clients: {
        [firstId]: { uuid: firstId, hidden: true },
      },
      statuses: {
        [firstId]: { online: true },
      },
    })
    mocks.getNodesLatestStatus.mockResolvedValue(null)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(9)
    expect(store.detailState?.status).toBe('missing')
    expect(store.nodes).toEqual([])
    expect(store.homeNodesByUuid.size).toBe(0)
  })

  it('aborts detail status on logout before accepting a guest response for the same UUID', async () => {
    const store = useNodesStore()
    mocks.getDashboard.mockResolvedValueOnce(snapshot(firstId))
    await syncDashboardRoute('instance-detail', firstId)
    const pending = deferred<object>()
    mocks.getNodesLatestStatus.mockReturnValueOnce(pending.promise)
    await vi.advanceTimersByTimeAsync(3000)
    const signal = mocks.getNodesLatestStatus.mock.calls[0]?.[1] as AbortSignal
    auth.loggedIn = false
    auth.epoch++
    expect(signal.aborted).toBe(true)
    expect(store.nodes).toEqual([])
    await vi.advanceTimersByTimeAsync(0)
    expect(store.detailState?.status).toBe('missing')
    pending.reject(new RpcError(401, 'old session'))
    await vi.advanceTimersByTimeAsync(0)
    expect(mocks.close).not.toHaveBeenCalled()
    expect(mocks.app.connectionError).toBe(false)
    expect(store.nodes).toEqual([])
  })

  it('ignores a stale cancellation after visibility resumes and coalesces current full refreshes', async () => {
    const pending = deferred<object>()
    mocks.getDashboard.mockReturnValueOnce(pending.promise)
    const old = initApp()
    const signal = mocks.getDashboard.mock.calls[0]?.[1] as AbortSignal
    page.setVisible(false)
    expect(signal.aborted).toBe(true)
    page.setVisible(true)
    const current = getInitManager()?.requestFullRefresh()
    await getInitManager()?.requestFullRefresh()
    await current
    pending.reject(new DOMException('cancelled', 'AbortError'))
    await old
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(mocks.app.connectionError).toBe(false)
    expect(vi.getTimerCount()).toBe(1)
  })

  it.each(['home', 'instance-detail'])('pauses on admin, loads settings once and refreshes immediately on return to %s', async (name) => {
    await syncDashboardRoute('admin')
    expect(mocks.app.loading).toBe(false)
    expect(mocks.app.publicSettings).toEqual({ theme_settings: {} })
    page.setVisible(false)
    page.setVisible(true)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(1)
    expect(mocks.getDashboard).not.toHaveBeenCalled()
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
    await syncDashboardRoute(name, firstId)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    const params = name === 'home'
      ? undefined
      : { uuid: firstId }
    expect(mocks.getDashboard).toHaveBeenCalledWith(params, expect.any(AbortSignal))
  })

  it('aborts an active home read on admin entry even if public settings fail', async () => {
    const pending = deferred<object>()
    mocks.getDashboard.mockReturnValueOnce(pending.promise)
    const home = initApp()
    const signal = mocks.getDashboard.mock.calls[0]?.[1] as AbortSignal
    mocks.getPublicSettings.mockRejectedValueOnce(new Error('settings offline'))
    await syncDashboardRoute('admin')
    expect(signal.aborted).toBe(true)
    expect(mocks.app.loading).toBe(false)
    pending.resolve(snapshot(firstId))
    await home
    await vi.advanceTimersByTimeAsync(30_000)
    expect(useNodesStore().dashboardReady).toBe(false)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
  })

  it('retries a failed public settings request on admin until success and then stops polling', async () => {
    const settings = {
      theme_settings: { dataUpdateInterval: 9 },
    }
    mocks.getPublicSettings
      .mockRejectedValueOnce(new ApiError('temporarily unavailable', 503))
      .mockResolvedValueOnce(settings)
    await syncDashboardRoute('admin')
    expect(mocks.app.loading).toBe(false)
    expect(mocks.app.connectionError).toBe(true)
    expect(vi.getTimerCount()).toBe(1)
    await vi.advanceTimersByTimeAsync(2999)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.app.publicSettings).toEqual(settings)
    expect(mocks.app.connectionError).toBe(false)
    expect(vi.getTimerCount()).toBe(0)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)
    expect(mocks.getDashboard).not.toHaveBeenCalled()
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
    expect(mocks.getNodes).not.toHaveBeenCalled()
  })

  it('reloads public settings after login even when the store retains the previous session', async () => {
    const previous = {
      theme_settings: { dataUpdateInterval: 30 },
    }
    const current = {
      theme_settings: { dataUpdateInterval: 1 },
    }
    mocks.getPublicSettings.mockResolvedValueOnce(previous).mockResolvedValueOnce(current)
    await initApp()
    await syncDashboardRoute('login')
    expect(getInitManager()).toBeNull()
    expect(mocks.app.publicSettings).toEqual(previous)
    await syncDashboardRoute('home')
    expect(mocks.app.publicSettings).toEqual(current)
    await vi.advanceTimersByTimeAsync(1000)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(29_000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)
  })

  it('keeps a succeeded dashboard when public settings fail after login and reschedules after retry', async () => {
    const previous = {
      theme_settings: { dataUpdateInterval: 3 },
    }
    const updated = {
      theme_settings: { dataUpdateInterval: 5 },
    }
    mocks.getPublicSettings
      .mockResolvedValueOnce(previous)
      .mockRejectedValueOnce(new ApiError('settings unavailable', 503))
      .mockResolvedValueOnce(updated)
    mocks.getDashboard.mockResolvedValue(snapshot(firstId))
    mocks.getNodesLatestStatus.mockResolvedValue({
      [firstId]: { online: true, cpu: 15 },
    })
    await initApp()
    await syncDashboardRoute('login')
    await syncDashboardRoute('home')
    const store = useNodesStore()
    expect(store.dashboardReady).toBe(true)
    expect(store.homeNodesByUuid.get(firstId)?.online).toBe(true)
    expect(mocks.app.connectionError).toBe(false)
    expect(mocks.app.publicSettings).toEqual(previous)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)

    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(3)
    expect(mocks.app.publicSettings).toEqual(updated)

    await vi.advanceTimersByTimeAsync(1999)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)

    await vi.advanceTimersByTimeAsync(5000)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(2)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(3)
  })

  it('surfaces connectionError on cold load when public settings fail until recovered on a fast tick', async () => {
    const loaded = {
      theme_settings: { dataUpdateInterval: 3 },
    }
    mocks.getPublicSettings
      .mockRejectedValueOnce(new ApiError('settings unavailable', 503))
      .mockResolvedValueOnce(loaded)
    mocks.getDashboard.mockResolvedValue(snapshot(firstId))
    mocks.getNodesLatestStatus.mockResolvedValue({
      [firstId]: { online: true, cpu: 12 },
    })
    await initApp()
    expect(useNodesStore().dashboardReady).toBe(true)
    expect(mocks.app.publicSettings).toBeNull()
    expect(mocks.app.connectionError).toBe(true)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)

    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    expect(mocks.app.publicSettings).toEqual(loaded)
    expect(mocks.app.connectionError).toBe(false)
  })

  it('does not block dashboard or fast status polls while public settings are still pending', async () => {
    const previous = {
      theme_settings: { dataUpdateInterval: 3 },
    }
    const updated = {
      theme_settings: { dataUpdateInterval: 5 },
    }
    const slowSettings = deferred<object>()
    mocks.getPublicSettings
      .mockResolvedValueOnce(previous)
      .mockReturnValueOnce(slowSettings.promise)
    mocks.getDashboard.mockResolvedValue(snapshot(firstId))
    mocks.getNodesLatestStatus
      .mockResolvedValueOnce({
        [firstId]: { online: true, cpu: 25 },
      })
      .mockResolvedValueOnce({
        [firstId]: { online: true, cpu: 35 },
      })
      .mockResolvedValueOnce({
        [firstId]: { online: true, cpu: 45 },
      })
    await initApp()
    await syncDashboardRoute('login')
    await syncDashboardRoute('home')
    const store = useNodesStore()
    expect(store.dashboardReady).toBe(true)
    expect(mocks.app.loading).toBe(false)
    expect(mocks.app.connectionError).toBe(false)
    expect(mocks.app.publicSettings).toEqual(previous)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)

    await vi.advanceTimersByTimeAsync(3000)
    expect(store.homeNodesByUuid.get(firstId)?.cpu).toBe(25)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)

    await vi.advanceTimersByTimeAsync(3000)
    expect(store.homeNodesByUuid.get(firstId)?.cpu).toBe(35)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(2)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)

    slowSettings.resolve(updated)
    await Promise.resolve()
    expect(mocks.app.publicSettings).toEqual(updated)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)

    await vi.advanceTimersByTimeAsync(4999)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1)
    expect(store.homeNodesByUuid.get(firstId)?.cpu).toBe(45)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(3)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)
  })

  it.each([200, 5000])('reschedules a pending long poll when delayed public settings shorten the interval after %ims', async (delayMs) => {
    const previous = {
      theme_settings: { dataUpdateInterval: 300 },
    }
    const faster = {
      theme_settings: { dataUpdateInterval: 1 },
    }
    const slowSettings = deferred<object>()
    mocks.getPublicSettings
      .mockResolvedValueOnce(previous)
      .mockReturnValueOnce(slowSettings.promise)
    mocks.getDashboard.mockResolvedValue(snapshot(firstId))
    mocks.getNodesLatestStatus.mockResolvedValue({
      [firstId]: { online: true, cpu: 42 },
    })
    await initApp()
    await syncDashboardRoute('login')
    await syncDashboardRoute('home')
    expect(mocks.app.publicSettings).toEqual(previous)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()

    await vi.advanceTimersByTimeAsync(delayMs)
    slowSettings.resolve(faster)
    await Promise.resolve()
    expect(mocks.app.publicSettings).toEqual(faster)

    const remaining = Math.max(0, 1000 - delayMs)
    if (remaining > 0) {
      await vi.advanceTimersByTimeAsync(remaining - 1)
      expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
      await vi.advanceTimersByTimeAsync(1)
    }
    else {
      await vi.advanceTimersByTimeAsync(0)
    }
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    expect(useNodesStore().homeNodesByUuid.get(firstId)?.cpu).toBe(42)

    await vi.advanceTimersByTimeAsync(1000)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(2)
  })

  it('respects the settings retry interval when persistent 503 retries run ahead of monitoring polls', async () => {
    const firstDashboard = deferred<object>()
    const recovered = {
      theme_settings: { dataUpdateInterval: 3 },
    }
    mocks.getPublicSettings
      .mockRejectedValueOnce(new ApiError('settings unavailable', 503))
      .mockRejectedValueOnce(new ApiError('settings still unavailable', 503))
      .mockResolvedValueOnce(recovered)
    mocks.getDashboard.mockReturnValueOnce(firstDashboard.promise)
    mocks.getNodesLatestStatus.mockResolvedValue({
      [firstId]: { online: true, cpu: 18 },
    })
    const boot = initApp()
    await Promise.resolve()
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(50)
    firstDashboard.resolve(snapshot(firstId))
    await boot

    await vi.advanceTimersByTimeAsync(2950)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()

    await vi.advanceTimersByTimeAsync(50)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)

    await vi.advanceTimersByTimeAsync(2949)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(3)
    expect(mocks.app.publicSettings).toEqual(recovered)
    expect(mocks.app.connectionError).toBe(false)

    await vi.advanceTimersByTimeAsync(50)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(2)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(3)
  })

  it('marks an invalid detail missing locally without a monitoring request', async () => {
    await syncDashboardRoute('instance-detail', 'invalid')
    await vi.advanceTimersByTimeAsync(30_000)
    expect(useNodesStore().detailState).toEqual({ uuid: 'invalid', status: 'missing' })
    expect(mocks.app.loading).toBe(false)
    expect(mocks.app.publicSettings).toBeTruthy()
    expect(mocks.getDashboard).not.toHaveBeenCalled()
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
  })

  it('waits for visibility to initialize and pauses until the next visible full refresh', async () => {
    page.setVisible(false)
    await initApp()
    expect(mocks.getDashboard).not.toHaveBeenCalled()
    page.setVisible(true)
    await vi.advanceTimersByTimeAsync(0)
    page.setVisible(false)
    await vi.advanceTimersByTimeAsync(15_000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
    page.setVisible(true)
    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
  })

  it('retries a failed explicit full refresh on the next tick', async () => {
    await initApp()
    mocks.getDashboard.mockRejectedValueOnce(new Error('connection lost'))
    getInitManager()?.requestFullRefresh()
    await vi.advanceTimersByTimeAsync(2999)
    expect(mocks.app.connectionError).toBe(true)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(3)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
    expect(mocks.app.connectionError).toBe(false)
  })

  it('destroys polling and clears nodes on a current-session 401', async () => {
    mocks.getDashboard.mockResolvedValueOnce({
      clients: {
        a: { uuid: 'a' },
      },
      statuses: {},
    })
    await initApp()
    mocks.getNodesLatestStatus.mockRejectedValueOnce(new RpcError(401, 'Unauthorized'))
    await vi.advanceTimersByTimeAsync(30_000)
    expect(mocks.close).toHaveBeenCalledTimes(1)
    expect(useNodesStore().nodes).toHaveLength(0)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
  })

  it.each(['idle', 'polling'])('cancels the post-auth refresh when logout tears down the manager while %s', async (phase) => {
    await initApp()
    const pending = deferred<object>()
    if (phase === 'polling') {
      mocks.getNodesLatestStatus.mockReturnValueOnce(pending.promise)
      await vi.advanceTimersByTimeAsync(3000)
      expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    }
    mocks.getDashboard.mockClear()
    mocks.getNodesLatestStatus.mockClear()
    auth.loggedIn = false
    auth.epoch += 1
    pending.resolve({})
    // AdminView resumes after awaiting auth.logout() and destroys the manager.
    await Promise.resolve()
    destroyInitManager()
    await vi.advanceTimersByTimeAsync(30_000)
    expect(mocks.getDashboard).not.toHaveBeenCalled()
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
  })

  it('refreshes once on the next timer when the new session keeps the dashboard', async () => {
    await initApp()
    auth.loggedIn = false
    auth.epoch += 1
    await Promise.resolve()
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(0)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(2)
    expect(mocks.getNodesLatestStatus).not.toHaveBeenCalled()
  })

  it.each(['initial', 'full', 'status'])('discards an old administrator %s response before refreshing as guest', async (kind) => {
    const store = useNodesStore()
    const initNodes = vi.spyOn(store, 'initNodes')
    const updateStatuses = vi.spyOn(store, 'updateNodeStatuses')
    const privateDashboard = {
      clients: {
        a: { uuid: 'a', ipv4: '192.0.2.1' },
      },
      statuses: { a: {} },
    }
    const pending = deferred<object>()
    if (kind === 'initial') {
      mocks.getDashboard.mockReturnValueOnce(pending.promise)
      void initApp()
    }
    else {
      mocks.getDashboard.mockResolvedValueOnce(privateDashboard)
      await initApp()
      expect(store.nodes).toHaveLength(1)
      if (kind === 'full') {
        mocks.getDashboard.mockReturnValueOnce(pending.promise)
        getInitManager()?.requestFullRefresh()
      }
      else {
        mocks.getNodesLatestStatus.mockReturnValueOnce(pending.promise)
        await vi.advanceTimersByTimeAsync(3000)
      }
    }
    initNodes.mockClear()
    auth.loggedIn = false
    auth.epoch += 1
    expect(store.nodes).toHaveLength(0)
    expect(store.homeNodesByUuid.size).toBe(0)
    pending.resolve(kind === 'status'
      ? privateDashboard.statuses
      : privateDashboard)
    await vi.advanceTimersByTimeAsync(0)
    expect(initNodes).toHaveBeenCalledTimes(1)
    expect(initNodes).toHaveBeenCalledWith({}, {})
    expect(updateStatuses).not.toHaveBeenCalled()
    expect(store.nodes).toHaveLength(0)
  })
})
