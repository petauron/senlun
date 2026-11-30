import type { RouteLocationNormalizedLoaded } from 'vue-router'
import type { DashboardResponse, KomariRpc } from '@/utils/rpc'
import { watch } from 'vue'
import { useAppStore } from '@/stores/app'
import { useAuthStore } from '@/stores/auth'
import { useNodesStore } from '@/stores/nodes'
import { ApiError, getSharedApi } from '@/utils/api'
import { getSharedRpc, RpcError } from '@/utils/rpc'

const UUID_PATTERN = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i

class InitManager {
  private readonly rpc: KomariRpc
  private readonly appStore: ReturnType<typeof useAppStore>
  private readonly nodesStore: ReturnType<typeof useNodesStore>
  private pollTimer: ReturnType<typeof setTimeout> | null = null
  private isPolling = false
  private isInitialized = false
  private isDestroyed = false
  private fullRefreshPending = false
  private refreshAfterPoll = false
  private targetUuid: string | null = null
  private lastSnapshotAt = 0
  private lastDashboardStatusKeys = new Set<string>()
  private authEpoch = 0
  private readonly stopAuthWatch: () => void

  private readonly onVisibilityChange = (): void => {
    if (document.visibilityState === 'visible')
      this.requestFullRefresh()
    else
      this.stopPolling()
  }

  constructor() {
    this.rpc = getSharedRpc()
    this.appStore = useAppStore()
    this.nodesStore = useNodesStore()
    const auth = useAuthStore()
    this.stopAuthWatch = watch([
      () => auth.loggedIn,
      () => auth.epoch,
    ], () => {
      if (this.isDestroyed)
        return
      this.authEpoch += 1
      this.nodesStore.clearNodes()
      this.lastDashboardStatusKeys.clear()
      this.fullRefreshPending = true
      this.stopPolling()
      if (this.isPolling)
        this.refreshAfterPoll = true
      else if (document.visibilityState === 'visible')
        this.schedulePoll(0)
    }, { flush: 'sync' })
    document.addEventListener('visibilitychange', this.onVisibilityChange)
  }

  private getPollInterval(): number {
    const interval = this.appStore.publicSettings?.theme_settings?.dataUpdateInterval
    return typeof interval === 'number' && interval >= 1 && interval <= 300
      ? interval * 1000
      : 3000
  }

  async init(): Promise<void> {
    if (this.isInitialized)
      return
    await this.poll()
  }

  async syncTarget(uuid: string | null, force: boolean): Promise<void> {
    if (this.targetUuid === uuid && !force) {
      await this.init()
      return
    }
    this.targetUuid = uuid
    await this.requestFullRefresh()
  }

  async requestFullRefresh(): Promise<void> {
    if (this.isDestroyed)
      return
    this.fullRefreshPending = true
    this.stopPolling()
    if (this.isPolling)
      this.refreshAfterPoll = true
    else
      await this.poll()
  }

  private async poll(): Promise<void> {
    if (this.isPolling || this.isDestroyed || document.visibilityState !== 'visible')
      return
    this.isPolling = true
    const epoch = this.authEpoch
    const uuid = this.targetUuid
    const stale = () => this.isDestroyed || epoch !== this.authEpoch || uuid !== this.targetUuid
    const full = !this.isInitialized || this.fullRefreshPending
      || Date.now() - this.lastSnapshotAt >= Math.max(30_000, this.getPollInterval())
    this.fullRefreshPending = false
    this.refreshAfterPoll = false
    try {
      if (full) {
        // Join even failed requests before retrying so pending reads stay bounded.
        const [settings, snapshot] = await Promise.allSettled([
          this.isInitialized
            ? undefined
            : getSharedApi().getPublicSettings(),
          uuid
            ? this.readNode(uuid)
            : this.rpc.getDashboard(),
        ])
        if (stale())
          return
        if (settings.status === 'rejected')
          throw settings.reason
        if (snapshot.status === 'rejected')
          throw snapshot.reason
        if (settings.value)
          this.appStore.publicSettings = settings.value
        if ('client' in snapshot.value) {
          const { client, status } = snapshot.value
          const visibleClient = client?.hidden && !useAuthStore().loggedIn
            ? null
            : client
          this.nodesStore.upsertNode(snapshot.value.uuid, visibleClient, status)
        }
        else {
          this.applyDashboard(snapshot.value)
        }
        this.lastSnapshotAt = Date.now()
        this.isInitialized = true
      }
      else if (uuid) {
        const status = await this.rpc.getNodesLatestStatus({ uuid })
        if (stale())
          return
        if (status)
          this.nodesStore.updateNodeStatuses({ [uuid]: status })
      }
      else {
        const statuses = await this.rpc.getNodesLatestStatus()
        if (stale())
          return
        this.nodesStore.updateNodeStatuses(statuses)
        const keys = Object.keys(statuses)
        if (keys.length !== this.lastDashboardStatusKeys.size || keys.some(key => !this.lastDashboardStatusKeys.has(key)))
          this.requestFullRefresh()
      }
      this.appStore.connectionError = false
    }
    catch (error) {
      if (stale())
        return
      if (full)
        this.fullRefreshPending = true
      if ((error instanceof RpcError && error.code === 401) || (error instanceof ApiError && error.statusCode === 401)) {
        this.destroy()
        this.appStore.loading = false
        return
      }
      const message = error instanceof RpcError
        ? error.message
        : String(error)
      console.warn('[Senlun] Connection failed; retrying:', message)
      this.appStore.connectionError = true
    }
    finally {
      this.isPolling = false
      if (!this.isDestroyed) {
        this.appStore.loading = false
        this.stopPolling()
        if (document.visibilityState === 'visible') {
          if (epoch !== this.authEpoch) {
            // Logout teardown can still be queued behind this response's microtask.
            this.schedulePoll(0)
          }
          else if (this.refreshAfterPoll) {
            void this.poll()
          }
          else {
            this.schedulePoll(this.getPollInterval())
          }
        }
      }
    }
  }

  private async readNode(uuid: string) {
    const [client, status] = await Promise.allSettled([
      this.rpc.getNodes({ uuid }),
      this.rpc.getNodesLatestStatus({ uuid }),
    ])
    if (client.status === 'rejected')
      throw client.reason
    if (status.status === 'rejected')
      throw status.reason
    return { uuid, client: client.value, status: status.value }
  }

  private applyDashboard(dashboard: DashboardResponse): void {
    // The Service enforces visibility; also discard hidden data from guest UI state.
    const clients = useAuthStore().loggedIn
      ? dashboard.clients
      : Object.fromEntries(Object.entries(dashboard.clients).filter(([, client]) => !client.hidden))
    this.nodesStore.initNodes(clients, dashboard.statuses)
    this.lastDashboardStatusKeys = new Set(Object.keys(dashboard.statuses))
  }

  private schedulePoll(delay: number): void {
    this.pollTimer = setTimeout(() => void this.poll(), delay)
  }

  stopPolling(): void {
    if (this.pollTimer) {
      clearTimeout(this.pollTimer)
      this.pollTimer = null
    }
  }

  destroy(): void {
    this.isDestroyed = true
    this.stopAuthWatch()
    document.removeEventListener('visibilitychange', this.onVisibilityChange)
    this.stopPolling()
    this.rpc.close()
    this.nodesStore.clearNodes()
    this.isInitialized = false
  }
}

let initManager: InitManager | null = null

export async function initApp(): Promise<void> {
  initManager ??= new InitManager()
  await initManager.init()
}

export function getInitManager(): InitManager | null {
  return initManager
}

export function destroyInitManager(): void {
  initManager?.destroy()
  initManager = null
}

export async function syncDashboardRoute(
  name: RouteLocationNormalizedLoaded['name'],
  previous?: RouteLocationNormalizedLoaded['name'],
  id?: string | string[],
): Promise<void> {
  if (name === 'login') {
    destroyInitManager()
    useAppStore().loading = false
    return
  }
  const uuid = name === 'instance-detail' && typeof id === 'string' && UUID_PATTERN.test(id)
    ? id
    : null
  initManager ??= new InitManager()
  await initManager.syncTarget(uuid, previous === 'admin' && (name === 'home' || name === 'instance-detail'))
}
