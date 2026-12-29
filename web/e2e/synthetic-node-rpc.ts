import type { Route } from '@playwright/test'
import type { NodeStatus, WireClient, WireDashboard } from '../src/utils/rpc'

interface RpcRequest {
  id?: number
  method?: string
  params?: { uuid?: string }
}

export function createSyntheticNodeRpc(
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

  return async (route: Route, body: RpcRequest | null) => {
    const uuid = body?.params?.uuid
    const dashboard = body?.method === 'common:getDashboard'
    const latest = body?.method === 'common:getNodesLatestStatus'
    if (!body || (!dashboard && !latest) || (uuid && !overrides.some(node => node.uuid === uuid))) {
      await route.continue()
      return
    }

    // Synthetic IDs share one real node.
    const response = await route.fetch({
      postData: {
        jsonrpc: '2.0',
        id: body.id,
        method: body.method,
        params: {},
      },
    })
    if (!response.ok()) {
      await route.fulfill({ response })
      return
    }

    if (latest) {
      const payload = await response.json() as { result?: Record<string, NodeStatus> }
      if (!payload.result) {
        await route.fulfill({ response })
        return
      }
      const statuses = projectStatuses(payload.result, uuid, true)
      const result = uuid
        ? statuses[uuid] ?? null
        : statuses
      await route.fulfill({
        response,
        json: { ...payload, result },
      })
      return
    }

    const payload = await response.json() as { result?: WireDashboard }
    if (!payload.result) {
      await route.fulfill({ response })
      return
    }
    const original = payload.result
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
      json: {
        ...payload,
        result: { ...original, clients, statuses },
      },
    })
  }
}
