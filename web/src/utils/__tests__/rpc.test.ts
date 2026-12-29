import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useNodesStore } from '@/stores/nodes'
import { RpcClient, SenlunRpc } from '../rpc'

beforeEach(() => {
  vi.stubGlobal('window', {
    location: { origin: 'https://senlun.example' },
  })
  setActivePinia(createPinia())
})

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('compact RPC projections', () => {
  it('restores bucket times and preserves offline traffic through a status update', async () => {
    const rpc = new SenlunRpc()
    const selected = { source: 'local', status: 'ready', used_bytes: 123 }
    const call = vi.spyOn(RpcClient.prototype, 'call').mockResolvedValue({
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
    const { clients, statuses } = await rpc.getDashboard()
    expect(call).toHaveBeenCalledWith('common:getDashboard', {}, undefined)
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
    call.mockResolvedValue({
      a: { online: false },
    })
    store.updateNodeStatuses(await rpc.getNodesLatestStatus())
    expect(store.nodes[0]?.selected_traffic).toEqual(selected)
  })

  it('sends minimal params for scoped and bulk status reads and chart history', async () => {
    const rpc = new SenlunRpc()
    const call = vi.spyOn(RpcClient.prototype, 'call')
      .mockResolvedValueOnce({
        probe_window: { start: 0, width: 60_000 },
        clients: {},
        statuses: {},
      })
      .mockResolvedValue({})
    const signal = new AbortController().signal
    await rpc.getDashboard({ uuid: 'a' }, signal)
    await rpc.getNodesLatestStatus(undefined, signal)
    await rpc.getNodesLatestStatus({ uuid: 'a' }, signal)
    await rpc.getLoadRecords('a', 4, 1000, signal)
    expect(call.mock.calls).toEqual([
      [
        'common:getDashboard',
        { uuid: 'a' },
        signal,
      ],
      [
        'common:getNodesLatestStatus',
        {},
        signal,
      ],
      [
        'common:getNodesLatestStatus',
        { uuid: 'a' },
        signal,
      ],
      [
        'common:getRecords',
        {
          type: 'load',
          uuid: 'a',
          hours: 4,
          max_count: 1000,
        },
        signal,
      ],
    ])
  })
})
