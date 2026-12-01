import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useNodesStore } from '@/stores/nodes'
import { KomariRpc } from '../rpc'

beforeEach(() => {
  vi.stubGlobal('window', {
    location: { origin: 'https://senlun.example' },
  })
  setActivePinia(createPinia())
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('emerald projections', () => {
  it('restores bucket times and preserves offline traffic through a status update', async () => {
    const rpc = new KomariRpc()
    const selected = { source: 'provider', status: 'ready', used_bytes: 123 }
    const call = vi.spyOn(rpc.getClient(), 'call').mockResolvedValue({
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
    expect(call).toHaveBeenCalledWith('common:getDashboard', { view: 'emerald' }, undefined)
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

  it('accepts full probe objects and preserves their successful sample counts', async () => {
    const rpc = new KomariRpc()
    const point = {
      bucket: 0,
      time: 700,
      latency: 10,
      loss: 0,
      samples: 3,
      successful_samples: 3,
    }
    const legacy = {
      clients: {
        a: {
          probes: [
            {
              points: [point],
            },
          ],
        },
      },
      statuses: {},
    }
    const call = vi.spyOn(rpc.getClient(), 'call').mockResolvedValue(legacy)
    expect(await rpc.getDashboard()).toBe(legacy)
    call.mockResolvedValue({
      ...legacy,
      probe_window: { start: 0, width: 1 },
    })
    expect((await rpc.getDashboard()).clients.a?.probes?.[0]?.points).toEqual([point])
  })

  it('opts into compact scoped and bulk status reads and chart history', async () => {
    const rpc = new KomariRpc()
    const call = vi.spyOn(rpc.getClient(), 'call').mockResolvedValue({})
    const signal = new AbortController().signal
    await rpc.getDashboard({ uuid: 'a' }, signal)
    await rpc.getNodes({ uuid: 'a' }, signal)
    await rpc.getNodesLatestStatus(undefined, signal)
    await rpc.getNodesLatestStatus({ uuid: 'a' }, signal)
    await rpc.getNodeRecentStatus('a', 150, signal)
    await rpc.getLoadRecords('a', 4, 1000, signal)
    expect(call.mock.calls).toEqual([
      [
        'common:getDashboard',
        { uuid: 'a', view: 'emerald' },
        signal,
      ],
      [
        'common:getNodes',
        { uuid: 'a' },
        signal,
      ],
      [
        'common:getNodesLatestStatus',
        { view: 'emerald' },
        signal,
      ],
      [
        'common:getNodesLatestStatus',
        { uuid: 'a', view: 'emerald' },
        signal,
      ],
      [
        'common:getNodeRecentStatus',
        { uuid: 'a', limit: 150, view: 'chart' },
        signal,
      ],
      [
        'common:getRecords',
        {
          type: 'load',
          uuid: 'a',
          hours: 4,
          max_count: 1000,
          view: 'chart',
        },
        signal,
      ],
    ])
  })
})
