import type { Route } from '@playwright/test'
import type { NodeStatus, WireClient, WireDashboard } from '../src/utils/monitoring'

const NODE_STATUS_RE = /^\/api\/v1\/nodes\/([^/]+)\/status$/

export function createSyntheticNodeApi(
  overrides: (Partial<WireClient> & { uuid: string })[],
  prepareTemplate?: (client: WireClient) => void,
  projectStatus?: (uuid: string, status: NodeStatus, latest: boolean) => NodeStatus,
) {
  let templateUuid: string | undefined

  function projectStatuses(original: Record<string, NodeStatus>, uuid?: string, latest = false) {
    const source = templateUuid
      ? original[templateUuid]
      : Object.values(original)[0]
    const statuses: Record<string, NodeStatus> = uuid
      ? {}
      : { ...original }
    if (source) {
      for (const node of overrides) {
        if (!uuid || uuid === node.uuid) {
          statuses[node.uuid] = projectStatus?.(node.uuid, source, latest) ?? source
        }
      }
    }
    return statuses
  }

  return async (route: Route) => {
    const url = new URL(route.request().url())
    const dashboard = url.pathname === '/api/v1/dashboard'
    const statusMatch = NODE_STATUS_RE.exec(url.pathname)
    const latest = url.pathname === '/api/v1/nodes/statuses' || Boolean(statusMatch)
    const uuid = dashboard
      ? url.searchParams.get('uuid') || undefined
      : statusMatch
        ? decodeURIComponent(statusMatch[1])
        : undefined
    if ((!dashboard && !latest) || (uuid && !overrides.some(node => node.uuid === uuid))) {
      await route.continue()
      return
    }

    // Synthetic IDs share one real node.
    const fetchUrl = latest
      ? `${url.origin}/api/v1/nodes/statuses`
      : `${url.origin}/api/v1/dashboard`
    const response = await route.fetch({ url: fetchUrl })
    if (!response.ok()) {
      await route.fulfill({ response })
      return
    }

    if (latest) {
      const payload = await response.json() as Record<string, NodeStatus> | null
      if (!payload || typeof payload !== 'object') {
        await route.fulfill({ response })
        return
      }
      const statuses = projectStatuses(payload, uuid, true)
      const result = uuid
        ? statuses[uuid] ?? null
        : statuses
      await route.fulfill({
        response,
        json: result,
      })
      return
    }

    const original = await response.json() as WireDashboard | null
    if (!original || typeof original !== 'object') {
      await route.fulfill({ response })
      return
    }
    const clients: Record<string, WireClient> = uuid
      ? {}
      : { ...original.clients }
    const template = Object.values(original.clients)[0]
    templateUuid = template?.uuid
    if (template) {
      prepareTemplate?.(template)
      for (const node of overrides) {
        if (!uuid || uuid === node.uuid) {
          clients[node.uuid] = {
            ...template,
            ...node,
          }
        }
      }
    }
    const statuses = projectStatuses(original.statuses, uuid)
    await route.fulfill({
      response,
      json: { ...original, clients, statuses },
    })
  }
}
