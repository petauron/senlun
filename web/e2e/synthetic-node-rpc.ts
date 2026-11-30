import type { Route } from '@playwright/test'
import type { Client, DashboardResponse, NodeStatus } from '../src/utils/rpc'

interface RpcRequest {
  id?: number
  method?: string
  params?: { uuid?: string }
}

export function createSyntheticNodeRpc(
  overrides: (Partial<Client> & { uuid: string })[],
  prepareTemplate?: (client: Client) => void,
) {
  const nodes = new Map<string, { client: Client, status: NodeStatus | null }>()

  return async (route: Route, body: RpcRequest | null) => {
    const uuid = body?.method === 'common:getNodes' || body?.method === 'common:getNodesLatestStatus'
      ? body.params?.uuid
      : undefined
    if (!body || (body.method !== 'common:getDashboard' && !overrides.some(node => node.uuid === uuid))) {
      await route.continue()
      return
    }

    // A direct detail navigation can request the fixture before the first dashboard.
    if (!uuid || !nodes.has(uuid)) {
      // The fixture also serves getNodes, whose clients use full probe objects.
      const response = await route.fetch({
        postData: {
          jsonrpc: '2.0',
          id: body.id,
          method: 'common:getDashboard',
          params: { view: 'full' },
        },
      })
      if (!response.ok()) {
        await route.fulfill({ response })
        return
      }
      const payload = await response.json() as { result?: DashboardResponse }
      if (!payload.result) {
        await route.fulfill({ response })
        return
      }
      const { clients, statuses } = payload.result
      const template = Object.values(clients)[0]
      nodes.clear()
      if (template) {
        prepareTemplate?.(template)
        const templateStatus = statuses[template.uuid]
        for (const override of overrides) {
          const client = {
            ...template,
            ...override,
          }
          const status = templateStatus
            ? { ...templateStatus, client: client.uuid }
            : null
          nodes.set(client.uuid, { client, status })
          clients[client.uuid] = client
          if (status)
            statuses[client.uuid] = status
        }
      }
      if (!uuid) {
        await route.fulfill({ response, json: payload })
        return
      }
    }

    const node = uuid
      ? nodes.get(uuid)
      : undefined
    const result = body.method === 'common:getNodes'
      ? node?.client
      : node?.status
    await route.fulfill({
      json: { jsonrpc: '2.0', id: body.id, result: result ?? null },
    })
  }
}
