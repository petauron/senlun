import type { NodeProbe } from '../rpc'
import type { NodeData } from '@/stores/nodes'
import { describe, expect, it } from 'vitest'
import { getPriceTags, getProbeToneColor, selectHomeProbes } from '../nodeHelpers'
import { summarizeNodeCapacity } from '../nodeSummary'
import { parseTags } from '../tagHelper'

function probe(id: string, name = id): NodeProbe {
  return {
    id,
    name,
    kind: 'tcp',
    interval_seconds: 60,
    samples: 0,
    avg_latency_ms: null,
    loss_percent: null,
    points: [],
  }
}

describe('node helpers', () => {
  it('selects up to three home probes per IP version and pads empty slots', () => {
    const v4 = [
      probe('a', '电信'),
      probe('b', '联通'),
      probe('c', '移动'),
    ]
    const v6 = [
      probe('d', '电信 IPv6'),
    ]
    expect(selectHomeProbes([
      ...v4,
      ...v6,
    ], 'ipv4')).toEqual(v4)
    expect(selectHomeProbes([
      ...v4,
      ...v6,
    ], 'ipv6')).toEqual([v6[0], null, null])
    expect(selectHomeProbes([], 'ipv4')).toEqual([null, null, null])
  })

  it('formats free, paid, and long-term price tags for card and list views', () => {
    const freeNode = {
      price: 0,
      billing_cycle: 30,
      currency: 'CNY',
      expired_at: '',
    } as NodeData
    expect(getPriceTags(freeNode)).toEqual([
      { text: '免费' },
    ])
    expect(getPriceTags({ ...freeNode, expired_at: '9999-01-01T00:00:00Z' })).toEqual([
      { text: '免费' },
      { text: '长期' },
    ])
    expect(getPriceTags(freeNode, 'list')).toEqual([
      { text: '免费' },
    ])
    expect(getPriceTags({ ...freeNode, price: 10 })).toEqual([
      { text: '¥10/月' },
    ])
  })

  it('maps latency and loss boundaries to tone colors', () => {
    expect([60, 100, 160, 200, 201].map(value => getProbeToneColor('latency', value))).toEqual([
      '#5EEAA6',
      '#47B592',
      '#A3E635',
      '#FACC15',
      '#F43F5E',
    ])
    expect([1, 3, 6, 9, 10].map(value => getProbeToneColor('loss', value))).toEqual([
      '#5EEAA6',
      '#47B592',
      '#A3E635',
      '#FACC15',
      '#F43F5E',
    ])
    expect(getProbeToneColor('latency', null)).toBeUndefined()
  })

  it('excludes retained offline samples from current capacity usage', () => {
    expect(summarizeNodeCapacity([
      {
        online: true,
        ram: 4,
        mem_total: 16,
        disk: 20,
        disk_total: 100,
      },
      {
        online: false,
        ram: 12,
        mem_total: 32,
        disk: 80,
        disk_total: 200,
      },
    ])).toEqual({
      memory: { used: 4, total: 48 },
      disk: { used: 20, total: 300 },
    })
  })

  it('parses explicit tag colors and assigns restrained defaults while skipping empty entries', () => {
    expect(parseTags('V4<green>; CTGGIA-9929-CMI<blue>; 带宽1G<violet>').map(({ text, color }) => ({ text, color }))).toEqual([
      { text: 'V4', color: 'green' },
      { text: 'CTGGIA-9929-CMI', color: 'blue' },
      { text: '带宽1G', color: 'violet' },
    ])
    expect(parseTags(' 马来西亚 ; V4 ; ; <blue> ; 带宽1G ').map(({ text, color }) => ({ text, color }))).toEqual([
      { text: '马来西亚', color: 'gray' },
      { text: 'V4', color: 'green' },
      { text: '带宽1G', color: 'blue' },
    ])
  })
})
