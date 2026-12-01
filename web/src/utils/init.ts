import type { RouteLocationNormalizedLoaded } from 'vue-router'
import type { DashboardResponse } from '@/utils/rpc'
import { watch } from 'vue'
import { useAppStore } from '@/stores/app'
import { useAuthStore } from '@/stores/auth'
import { useNodesStore } from '@/stores/nodes'
import { ApiError, getSharedApi } from '@/utils/api'
import { getSharedRpc, RpcError } from '@/utils/rpc'

export const UUID_PATTERN = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i

type DashboardTarget = { kind: 'home' } | { kind: 'detail', uuid: string } | { kind: 'paused' }

class InitManager {
  private readonly rpc = getSharedRpc()
  private readonly appStore = useAppStore()
  private readonly nodesStore = useNodesStore()
  private target: DashboardTarget = { kind: 'paused' }
  private pollTimer: ReturnType<typeof setTimeout> | null = null
  private pollScheduledAt: number | null = null
  private pollScheduledDelay: number | null = null
  private controller: AbortController | null = null
  private inFlight: Promise<void> | null = null
  private requestVersion = 0
  private isDestroyed = false
  private fullRefreshPending = true
  private monitoringFailed = false
  private settingsLoaded = false
  private settingsFailed = false
  private settingsVersion = 0
  private settingsController: AbortController | null = null
  private settingsInFlight: Promise<void> | null = null
  private settingsTimer: ReturnType<typeof setTimeout> | null = null
  private detailHasSample = false
  private lastSnapshotAt = 0
  private lastDashboardStatusKeys = new Set<string>()
  private readonly stopAuthWatch: () => void

  private readonly onVisibilityChange = (): void => {
    this.invalidate()
    if (document.visibilityState === 'visible') {
      void this.ensurePublicSettings()
      void this.poll()
    }
    else {
      this.cancelPublicSettings(false)
    }
  }

  constructor() {
    const auth = useAuthStore()
    this.stopAuthWatch = watch([
      () => auth.loggedIn,
      () => auth.epoch,
    ], () => {
      this.invalidate()
      this.cancelPublicSettings(true)
      this.nodesStore.clearNodes()
      this.lastDashboardStatusKeys.clear()
      this.markDetailLoading()
      // Allow synchronous auth changes and logout teardown to settle together.
      if (document.visibilityState === 'visible')
        this.schedulePoll(0)
    }, { flush: 'sync' })
    document.addEventListener('visibilitychange', this.onVisibilityChange)
  }

  private invalidate(): void {
    this.requestVersion++
    this.stopPolling()
    this.controller?.abort()
    this.controller = null
    this.inFlight = null
    this.fullRefreshPending = true
    this.detailHasSample = false
  }

  private cancelPublicSettings(resetLoaded: boolean): void {
    this.settingsVersion++
    if (this.settingsTimer !== null) {
      clearTimeout(this.settingsTimer)
      this.settingsTimer = null
    }
    this.settingsController?.abort()
    this.settingsController = null
    this.settingsInFlight = null
    if (resetLoaded) {
      this.settingsLoaded = false
      this.settingsFailed = false
    }
  }

  private syncConnectionError(): void {
    this.appStore.connectionError = this.monitoringFailed
      || (this.settingsFailed && !this.appStore.publicSettings)
  }

  private isCurrent(version: number): boolean {
    return version === this.requestVersion && !this.isDestroyed
  }

  private markDetailLoading(): void {
    if (this.target.kind === 'detail') {
      const uuid = this.target.uuid
      this.nodesStore.setDetailState({
        uuid,
        status: this.nodesStore.nodesByUuid.has(uuid)
          ? 'ready'
          : 'loading',
      })
    }
  }

  private getPollInterval(): number {
    const interval = this.appStore.publicSettings?.theme_settings?.dataUpdateInterval
    return typeof interval === 'number' && interval >= 1 && interval <= 300
      ? interval * 1000
      : 3000
  }

  async syncTarget(target: DashboardTarget): Promise<void> {
    const changedNode = target.kind === 'detail' && this.target.kind === 'detail' && target.uuid !== this.target.uuid
    if (target.kind !== this.target.kind || changedNode) {
      this.invalidate()
      this.target = target
      this.nodesStore.setDetailState(null)
      this.markDetailLoading()
      this.monitoringFailed = false
      this.syncConnectionError()
    }
    if (target.kind !== 'home')
      this.appStore.loading = false
    if (this.pollTimer === null && this.fullRefreshPending)
      await this.poll()
    else
      await this.inFlight
  }

  async requestFullRefresh(): Promise<void> {
    if (this.isDestroyed)
      return
    this.stopPolling()
    if (!this.inFlight || !this.fullRefreshPending) {
      this.fullRefreshPending = true
      this.markDetailLoading()
    }
    await this.poll()
  }

  private poll(): Promise<void> {
    if (this.isDestroyed || document.visibilityState !== 'visible')
      return Promise.resolve()
    if (this.inFlight)
      return this.inFlight
    const { target, requestVersion: version } = this
    const controller = new AbortController()
    this.controller = controller
    this.inFlight = this.read(target, version, controller.signal).catch((error: unknown) => {
      if (!this.isCurrent(version) || controller.signal.aborted)
        return
      if (this.isAuthError(error)) {
        this.appStore.loading = false
        destroyInitManager()
        return
      }
      if (target.kind === 'detail' && !this.nodesStore.nodesByUuid.has(target.uuid))
        this.nodesStore.setDetailState({ uuid: target.uuid, status: 'error' })
      this.monitoringFailed = true
      this.syncConnectionError()
      const message = error instanceof Error
        ? error.message
        : String(error)
      console.warn('[Senlun] Connection failed:', message)
    }).finally(() => {
      if (this.isCurrent(version)) {
        this.inFlight = null
        this.controller = null
        this.appStore.loading = false
        if (target.kind !== 'paused' && document.visibilityState === 'visible') {
          const refreshNow = this.fullRefreshPending && !this.monitoringFailed
          const delay = refreshNow
            ? 0
            : this.getPollInterval()
          this.schedulePoll(delay)
        }
      }
    })
    return this.inFlight
  }

  private isAuthError(error: unknown): boolean {
    return (error instanceof RpcError && error.code === 401)
      || (error instanceof ApiError && error.statusCode === 401)
  }

  private ensurePublicSettings(): Promise<void> {
    if (this.isDestroyed || document.visibilityState !== 'visible' || this.settingsLoaded)
      return Promise.resolve()
    if (this.settingsInFlight)
      return this.settingsInFlight
    if (this.settingsTimer !== null)
      return Promise.resolve()
    const version = this.settingsVersion
    const controller = new AbortController()
    this.settingsController = controller
    const finish = () => {
      if (this.isDestroyed || version !== this.settingsVersion)
        return
      this.settingsInFlight = null
      this.settingsController = null
      if (!this.settingsLoaded && document.visibilityState === 'visible') {
        this.settingsTimer = setTimeout(() => {
          this.settingsTimer = null
          void this.ensurePublicSettings()
        }, this.getPollInterval())
      }
    }
    this.settingsInFlight = getSharedApi().getPublicSettings(controller.signal).then((settings) => {
      if (this.isDestroyed || version !== this.settingsVersion)
        return
      const previousInterval = this.getPollInterval()
      this.appStore.publicSettings = settings
      this.settingsLoaded = true
      this.settingsFailed = false
      this.syncConnectionError()
      finish()
      this.reschedulePollForIntervalChange(previousInterval, this.getPollInterval())
    }, (error: unknown) => {
      if (this.isDestroyed || version !== this.settingsVersion || controller.signal.aborted)
        return
      if (this.isAuthError(error)) {
        this.appStore.loading = false
        destroyInitManager()
        return
      }
      this.settingsFailed = true
      this.syncConnectionError()
      const message = error instanceof Error
        ? error.message
        : String(error)
      console.warn('[Senlun] Public settings refresh failed:', message)
      finish()
    })
    return this.settingsInFlight
  }

  private async read(target: DashboardTarget, version: number, signal: AbortSignal): Promise<void> {
    if (target.kind === 'paused') {
      await this.ensurePublicSettings()
      if (!this.isCurrent(version))
        return
      this.fullRefreshPending = false
      this.monitoringFailed = false
      this.syncConnectionError()
      return
    }

    // Keep public settings decoupled so slow or failing metadata never blocks live monitoring.
    void this.ensurePublicSettings()

    const due = Date.now() - this.lastSnapshotAt >= Math.max(30_000, this.getPollInterval())
    if (!this.fullRefreshPending && !due) {
      if (target.kind === 'home') {
        const statuses = await this.rpc.getNodesLatestStatus(undefined, signal)
        if (!this.isCurrent(version))
          return
        this.nodesStore.updateNodeStatuses(statuses)
        for (const key of this.lastDashboardStatusKeys) {
          if (!Object.hasOwn(statuses, key)) {
            this.nodesStore.clearNodeStatus(key)
            this.fullRefreshPending = true
          }
        }
        if (Object.keys(statuses).length !== this.lastDashboardStatusKeys.size)
          this.fullRefreshPending = true
      }
      else {
        const { uuid } = target
        const status = await this.rpc.getNodesLatestStatus({ uuid }, signal)
        if (!this.isCurrent(version))
          return
        if (status) {
          this.nodesStore.updateNodeStatuses({ [uuid]: status })
          if (!this.detailHasSample) {
            this.detailHasSample = true
            this.fullRefreshPending = true
          }
        }
        else if (this.detailHasSample) {
          this.nodesStore.clearNodeStatus(uuid)
          this.detailHasSample = false
          this.fullRefreshPending = true
        }
      }
    }
    if (this.fullRefreshPending || due) {
      this.fullRefreshPending = true
      const params = target.kind === 'detail'
        ? { uuid: target.uuid }
        : undefined
      const dashboard = await this.rpc.getDashboard(params, signal)
      if (!this.isCurrent(version))
        return
      this.applyDashboard(target, dashboard)
      this.lastSnapshotAt = Date.now()
      this.fullRefreshPending = false
    }
    this.monitoringFailed = false
    this.syncConnectionError()
  }

  private applyDashboard(target: Exclude<DashboardTarget, { kind: 'paused' }>, dashboard: DashboardResponse): void {
    const loggedIn = useAuthStore().loggedIn
    if (target.kind === 'detail') {
      const { uuid } = target
      const client = dashboard.clients[uuid]
      const visible = client && (loggedIn || !client.hidden)
        ? client
        : null
      const status = visible
        ? dashboard.statuses[uuid] ?? null
        : null
      this.nodesStore.upsertNode(uuid, visible, status)
      this.detailHasSample = Boolean(status)
      this.nodesStore.setDetailState({
        uuid,
        status: visible ? 'ready' : 'missing',
      })
      return
    }
    const clients = loggedIn
      ? dashboard.clients
      : Object.fromEntries(Object.entries(dashboard.clients).filter(([, client]) => !client.hidden))
    this.nodesStore.initNodes(clients, dashboard.statuses)
    this.lastDashboardStatusKeys = new Set(Object.keys(dashboard.statuses))
  }

  private reschedulePollForIntervalChange(previousInterval: number, nextInterval: number): void {
    if (
      nextInterval === previousInterval
      || this.pollTimer === null
      || this.pollScheduledAt === null
      || this.pollScheduledDelay === null
      || this.pollScheduledDelay <= 0
      || this.inFlight !== null
      || this.target.kind === 'paused'
      || document.visibilityState !== 'visible'
    ) {
      return
    }
    const elapsed = Math.max(0, Date.now() - this.pollScheduledAt)
    this.schedulePoll(Math.max(0, nextInterval - elapsed))
  }

  private schedulePoll(delay: number): void {
    this.stopPolling()
    this.pollScheduledAt = Date.now()
    this.pollScheduledDelay = delay
    this.pollTimer = setTimeout(() => {
      this.pollTimer = null
      this.pollScheduledAt = null
      this.pollScheduledDelay = null
      void this.poll()
    }, delay)
  }

  private stopPolling(): void {
    if (this.pollTimer !== null) {
      clearTimeout(this.pollTimer)
      this.pollTimer = null
    }
    this.pollScheduledAt = null
    this.pollScheduledDelay = null
  }

  destroy(): void {
    this.isDestroyed = true
    this.invalidate()
    this.cancelPublicSettings(true)
    this.stopAuthWatch()
    document.removeEventListener('visibilitychange', this.onVisibilityChange)
    this.rpc.close()
    this.nodesStore.clearNodes()
  }
}

let initManager: InitManager | null = null

export function getInitManager(): InitManager | null {
  return initManager
}

export function destroyInitManager(): void {
  initManager?.destroy()
  initManager = null
}

export async function syncDashboardRoute(
  name: RouteLocationNormalizedLoaded['name'],
  id?: string | string[],
): Promise<void> {
  if (name === 'login') {
    destroyInitManager()
    useAppStore().loading = false
    return
  }
  initManager ??= new InitManager()
  if (name === 'home') {
    await initManager.syncTarget({ kind: 'home' })
  }
  else if (name === 'instance-detail' && typeof id === 'string' && UUID_PATTERN.test(id)) {
    await initManager.syncTarget({ kind: 'detail', uuid: id })
  }
  else {
    const settings = initManager.syncTarget({ kind: 'paused' })
    const uuid = String(id ?? '')
    useNodesStore().setDetailState(name === 'instance-detail'
      ? { uuid, status: 'missing' }
      : null)
    await settings
  }
}

export function initApp(): Promise<void> {
  return syncDashboardRoute('home')
}
