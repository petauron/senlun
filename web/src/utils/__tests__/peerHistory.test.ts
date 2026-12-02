import type { PeerHistoryPoint } from '@/utils/rpc'
import { describe, expect, it } from 'vitest'
import { formatPeerFailurePercent, peerFailurePercent, peerHistorySeries } from '@/utils/peerHistory'

const width = 300_000
const first = width * 100
const point: PeerHistoryPoint = {
  bucket_unix_ms: first,
  family: 4,
  kind: 'icmp',
  latency_ms: 12,
  successes: 3,
  timeouts: 1,
  failures: 2,
  unavailable: 100,
}

describe('peer history', () => {
  it('keeps rare failures and successes distinct from exact zero and total loss', () => {
    expect(formatPeerFailurePercent(0)).toBe('0%')
    expect(formatPeerFailurePercent(100 / 100_000)).toBe('<0.01%')
    expect(formatPeerFailurePercent(99.999)).toBe('>99.99%')
    expect(formatPeerFailurePercent(100)).toBe('100%')
    expect(formatPeerFailurePercent(null)).toBe('无有效样本')
  })

  it('distinguishes ICMP loss, TCP failures, real zero and absent attempts', () => {
    expect(peerFailurePercent(point)).toBe(25)
    expect(peerFailurePercent({ ...point, kind: 'tcp' })).toBe(50)
    expect(peerFailurePercent({ ...point, timeouts: 0 })).toBe(0)
    expect(peerFailurePercent({ ...point, successes: 0, timeouts: 0 })).toBeNull()
  })

  it('preserves directional family gaps without turning missing data into zero', () => {
    const series = peerHistorySeries({
      bucket_ms: width,
      start_unix_ms: first + 5,
      end_unix_ms: first + 2 * width,
      points: [
        point,
        { ...point, family: 6, bucket_unix_ms: first + width },
      ],
    })
    expect(series.map(line => line.label)).toEqual(['ICMP · IPv4', 'ICMP · IPv6'])
    expect(series[0].counts).toEqual({
      successes: 3,
      timeouts: 1,
      failures: 2,
      unavailable: 100,
    })
    expect(series[0].latency).toEqual([
      [first + 5, 12],
      [first + width, null],
      [first + 2 * width, null],
    ])
    expect(series[1].failures.map(([, value]) => value)).toEqual([null, 25, null])
  })
})
