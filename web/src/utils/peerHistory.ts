import type { PeerHistory, PeerHistoryPoint } from '@/utils/rpc'

const percentFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 })

export function formatPeerFailurePercent(rate: number | null): string {
  if (rate === null)
    return '无有效样本'
  if (rate > 0 && rate < 0.01)
    return '<0.01%'
  if (rate > 99.99 && rate < 100)
    return '>99.99%'
  return `${percentFormat.format(rate)}%`
}

export function peerFailurePercent(point: Pick<PeerHistoryPoint, 'kind' | 'successes' | 'timeouts' | 'failures'>): number | null {
  // ICMP failures whose sender never confirmed a transmitted packet do not
  // establish packet loss. A TCP handshake measurement has a failure rate.
  const unsuccessful = point.timeouts + (point.kind === 'tcp'
    ? point.failures
    : 0)
  const attempted = point.successes + unsuccessful
  return attempted
    ? 100 * unsuccessful / attempted
    : null
}

export function peerHistorySeries(history: PeerHistory) {
  const { bucket_ms: width, start_unix_ms: start, end_unix_ms: end } = history
  if (!Number.isFinite(width) || width <= 0 || !Number.isFinite(start) || !Number.isFinite(end) || end < start)
    return []
  const first = Math.floor(start / width) * width
  const count = Math.min(200, Math.floor((end - first) / width) + 1)
  const bySeries = new Map<string, {
    kind: PeerHistoryPoint['kind']
    family: PeerHistoryPoint['family']
    buckets: Map<number, PeerHistoryPoint>
  }>()
  for (const point of history.points) {
    const key = `${point.kind.toUpperCase()} · IPv${point.family}`
    const series = bySeries.get(key) ?? {
      kind: point.kind,
      family: point.family,
      buckets: new Map<number, PeerHistoryPoint>(),
    }
    series.buckets.set(point.bucket_unix_ms, point)
    bySeries.set(key, series)
  }

  return Array.from(bySeries, ([label, { kind, family, buckets }]) => {
    const counts = Array.from(buckets.values()).reduce((sum, point) => ({
      successes: sum.successes + point.successes,
      timeouts: sum.timeouts + point.timeouts,
      failures: sum.failures + point.failures,
      unavailable: sum.unavailable + point.unavailable,
    }), {
      successes: 0,
      timeouts: 0,
      failures: 0,
      unavailable: 0,
    })
    return {
      label,
      kind,
      family,
      counts,
      ratePercent: peerFailurePercent({ kind, ...counts }),
      latency: Array.from({ length: count }, (_, index): [number, number | null] => {
        const time = first + index * width
        return [
          Math.max(start, time),
          buckets.get(time)?.latency_ms ?? null,
        ]
      }),
      failures: Array.from({ length: count }, (_, index): [number, number | null] => {
        const time = first + index * width
        const point = buckets.get(time)
        return [
          Math.max(start, time),
          point
            ? peerFailurePercent(point)
            : null,
        ]
      }),
    }
  }).sort((a, b) => a.label.localeCompare(b.label))
}
