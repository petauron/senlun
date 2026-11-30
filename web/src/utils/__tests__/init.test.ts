import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { reactive } from 'vue'
import { useNodesStore } from '@/stores/nodes'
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
vi.mock('@/utils/api', () => ({
  ApiError: class ApiError extends Error {},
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
  const promise = new Promise<T>((done) => {
    resolve = done
  })
  return { promise, resolve }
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

  it('polls detail status and metadata on separate intervals and preserves other nodes', async () => {
    const store = useNodesStore()
    mocks.getDashboard.mockResolvedValue({
      clients: {
        [secondId]: { uuid: secondId, name: 'other' },
      },
      statuses: {},
    })
    await syncDashboardRoute('home')
    const other = store.nodesByUuid.get(secondId)
    mocks.getNodes.mockResolvedValue({ uuid: firstId, name: 'first' })
    mocks.getNodesLatestStatus.mockResolvedValue({ online: true, cpu: 1 })
    await syncDashboardRoute('instance-detail', 'home', firstId)
    expect(store.nodesByUuid.get(firstId)).toMatchObject({ name: 'first', cpu: 1 })
    mocks.getNodesLatestStatus.mockResolvedValue({ online: false, cpu: 0 })
    await vi.advanceTimersByTimeAsync(3000)
    expect(mocks.getNodes).toHaveBeenCalledTimes(1)
    expect(mocks.getNodesLatestStatus).toHaveBeenLastCalledWith({ uuid: firstId })
    expect(store.nodesByUuid.get(firstId)).toMatchObject({ name: 'first', online: false })
    mocks.getNodes.mockResolvedValue({ uuid: firstId, name: 'updated', probes: [] })
    await vi.advanceTimersByTimeAsync(27_000)
    expect(mocks.getNodes).toHaveBeenCalledTimes(2)
    expect(mocks.getNodes).toHaveBeenLastCalledWith({ uuid: firstId })
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    expect(store.nodesByUuid.get(firstId)).toMatchObject({ name: 'updated', probes: [], cpu: 0 })
    expect(store.nodesByUuid.get(secondId)).toBe(other)
  })

  it('removes a missing detail node and reconciles the full list on return home', async () => {
    const store = useNodesStore()
    mocks.getDashboard.mockResolvedValueOnce({
      clients: {
        [firstId]: { uuid: firstId },
        [secondId]: { uuid: secondId },
      },
      statuses: {},
    })
    await syncDashboardRoute('home')
    await syncDashboardRoute('instance-detail', 'home', firstId)
    expect(store.nodesByUuid.has(firstId)).toBe(false)
    expect(store.earthNodes.map(node => node.uuid)).toEqual([secondId])
    await syncDashboardRoute('home', 'instance-detail')
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
    expect(store.nodes).toHaveLength(0)
  })

  it('starts on one node and resets the slow interval on a detail parameter change', async () => {
    mocks.getNodes.mockImplementation(({ uuid }) => Promise.resolve({ uuid }))
    await syncDashboardRoute('instance-detail', undefined, firstId)
    await vi.advanceTimersByTimeAsync(27_000)
    await syncDashboardRoute('instance-detail', 'instance-detail', secondId)
    expect(mocks.getNodes).toHaveBeenCalledTimes(2)
    expect(mocks.getNodes).toHaveBeenLastCalledWith({ uuid: secondId })
    await vi.advanceTimersByTimeAsync(29_999)
    expect(mocks.getNodesLatestStatus).toHaveBeenLastCalledWith({ uuid: secondId })
    expect(mocks.getNodes).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.getNodes).toHaveBeenCalledTimes(3)
    expect(mocks.getPublicSettings).toHaveBeenCalledTimes(1)
    expect(mocks.getDashboard).not.toHaveBeenCalled()
    await syncDashboardRoute('home', 'instance-detail')
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
  })

  it('discards an old detail response after the target changes', async () => {
    const pending = deferred<object>()
    mocks.getNodes.mockReturnValueOnce(pending.promise)
    mocks.getNodes.mockResolvedValue({ uuid: secondId })
    const first = syncDashboardRoute('instance-detail', undefined, firstId)
    await syncDashboardRoute('instance-detail', 'instance-detail', secondId)
    pending.resolve({ uuid: firstId })
    await first
    await vi.advanceTimersByTimeAsync(0)
    expect(useNodesStore().nodes.map(node => node.uuid)).toEqual([secondId])
  })

  it('clears detail state synchronously and cancels both scoped reads on logout', async () => {
    const store = useNodesStore()
    mocks.getNodes.mockResolvedValue({ uuid: firstId })
    await syncDashboardRoute('instance-detail', undefined, firstId)
    expect(store.nodesByUuid.has(firstId)).toBe(true)
    const pending = deferred<object>()
    mocks.getNodesLatestStatus.mockReturnValueOnce(pending.promise)
    await vi.advanceTimersByTimeAsync(3000)
    auth.loggedIn = false
    auth.epoch += 1
    expect(store.nodes).toHaveLength(0)
    pending.resolve({ online: true })
    await Promise.resolve()
    destroyInitManager()
    await vi.advanceTimersByTimeAsync(30_000)
    expect(mocks.getNodes).toHaveBeenCalledTimes(1)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(2)
    expect(mocks.getDashboard).not.toHaveBeenCalled()
  })

  it.each(['home', 'instance-detail'])('coalesces admin return to %s with other refreshes behind the active request', async (name) => {
    await syncDashboardRoute('admin', 'home')
    const pending = deferred<object>()
    mocks.getNodesLatestStatus.mockReturnValueOnce(pending.promise)
    await vi.advanceTimersByTimeAsync(3000)
    await syncDashboardRoute(name, 'admin')
    page.setVisible(false)
    page.setVisible(true)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(mocks.getNodesLatestStatus).toHaveBeenCalledTimes(1)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(1)
    pending.resolve({})
    await vi.advanceTimersByTimeAsync(0)
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
  })

  it.each(['home', 'instance-detail'])('refreshes immediately on admin return to %s when idle', async (name) => {
    await syncDashboardRoute('admin')
    await syncDashboardRoute(name, 'admin')
    expect(mocks.getDashboard).toHaveBeenCalledTimes(2)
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
    expect(store.earthNodes).toHaveLength(0)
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
