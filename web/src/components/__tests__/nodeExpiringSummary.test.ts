import type { NodeData } from '@/stores/nodes'
import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createSSRApp } from 'vue'
import { renderToString } from 'vue/server-renderer'
import NodeCard from '@/components/NodeCard.vue'
import NodeExpiringSummary from '@/components/NodeExpiringSummary.vue'
import NodeGeneralCards from '@/components/NodeGeneralCards.vue'

vi.mock('@/stores/app', () => ({
  useAppStore: () => ({
    isDark: false,
    earthViewMode: 'cards',
    publicSettings: { daily_exchange_rates: false },
    getHomeProbeIPVersion: () => 'ipv4',
  }),
}))

vi.mock('vue-router', () => ({
  useRouter: () => ({}),
  RouterLink: () => null,
}))

vi.mock('@/components/NodeEarthMaps.vue', () => ({
  default: () => null,
}))

vi.mock('@/components/NodeProbeSummary.vue', () => ({
  default: () => null,
}))

vi.mock('@/utils/vueHelpers', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/utils/vueHelpers')>()
  const { ref } = await import('vue')
  return {
    ...actual,
    useMediaQuery: () => ref(true),
    useNow: () => ref(new Date(2026, 5, 1, 12, 0, 0)),
  }
})

const baseNode: NodeData = {
  uuid: 'demo-1',
  name: 'demo-edge-sg',
  cpu_name: '',
  virtualization: '',
  arch: '',
  cpu_cores: 2,
  os: 'Linux',
  kernel_version: '',
  region: 'SG',
  public_remark: '',
  mem_total: 1024,
  swap_total: 0,
  disk_total: 10240,
  weight: 1,
  price: 20,
  billing_cycle: 30,
  auto_renewal: false,
  currency: 'USD',
  expired_at: '',
  group: 'GroupA',
  tags: '',
  hidden: false,
  traffic_limit: 0,
  traffic_limit_type: 'sum',
  created_at: '',
  updated_at: '',
  online: true,
  time: '',
  cpu: 10,
  gpu: null,
  ram: 256,
  swap: 0,
  load: 0,
  load5: 0,
  load15: 0,
  temp: null,
  disk: 1024,
  net_in: 100,
  net_out: 200,
  net_total_up: 500,
  net_total_down: 1000,
  process: null,
  connections: null,
  connections_udp: null,
  uptime: 3600,
}

function makeNode(overrides: Partial<NodeData>): NodeData {
  return {
    ...baseNode,
    ...overrides,
  }
}

let pinia: ReturnType<typeof createPinia>

beforeEach(() => {
  pinia = createPinia()
  setActivePinia(pinia)
})

describe('node expiring summary', () => {
  it('renders empty output when no nodes expire within 30 days', async () => {
    const html = await renderToString(createSSRApp(NodeExpiringSummary, {
      nodes: [
        makeNode({ uuid: 'none', name: 'demo-none', expired_at: '' }),
        makeNode({ uuid: 'far', name: 'demo-far', expired_at: '2026-08-15T12:00:00' }),
        makeNode({ uuid: 'long', name: 'demo-long', expired_at: '9999-01-01T12:00:00' }),
      ],
    }))

    expect(html).toBe('<!---->')
    expect(html).not.toContain('即将到期')
  })

  it('hides automatically when only nodes expired over 30 days ago exist', async () => {
    const html = await renderToString(createSSRApp(NodeExpiringSummary, {
      nodes: [
        makeNode({ uuid: 'old-expired', name: 'demo-old-expired', expired_at: '2026-04-15T12:00:00' }),
      ],
    }))

    expect(html).toBe('<!---->')
    expect(html).not.toContain('即将到期')
  })

  it('renders collapsed summary strip by default with nearest expiry details', async () => {
    const html = await renderToString(createSSRApp(NodeExpiringSummary, {
      nodes: [
        makeNode({ uuid: 'late', name: 'demo-edge-jp', expired_at: '2026-06-12T12:00:00' }),
        makeNode({ uuid: 'soon', name: 'demo-edge-sg', expired_at: '2026-06-03T12:00:00' }),
      ],
    }))

    expect(html).toContain('aria-expanded="false"')
    expect(html).toContain('即将到期 · 2 个节点')
    expect(html).toContain('最近：demo-edge-sg（余 2 天）')
    expect(html).toContain('展开 ›')
    expect(html).not.toContain('即将到期节点列表')
  })

  it('prefixes recently overdue nodes with 已逾期 instead of 最近 in the summary strip', async () => {
    const html = await renderToString(createSSRApp(NodeExpiringSummary, {
      nodes: [
        makeNode({ uuid: 'soon', name: 'demo-edge-sg', expired_at: '2026-06-03T12:00:00' }),
        makeNode({ uuid: 'expired', name: 'demo-expired', expired_at: '2026-05-29T12:00:00' }),
      ],
    }))

    expect(html).toContain('即将到期 · 2 个节点')
    expect(html).toContain('已逾期：demo-expired（已过期 3 天）')
    expect(html).not.toContain('最近：demo-expired')
  })

  it('wraps the strip in a standalone card container when standalone is true', async () => {
    const html = await renderToString(createSSRApp(NodeExpiringSummary, {
      nodes: [
        makeNode({ uuid: 'soon', name: 'demo-edge-de', expired_at: '2026-06-05T12:00:00' }),
      ],
      standalone: true,
    }))

    expect(html).toContain('class="expiring-summary is-standalone"')
    expect(html).toContain('即将到期 · 1 个节点')
    expect(html).toContain('最近：demo-edge-de（余 4 天）')
  })

  it('shows cross-group expiring summary in NodeGeneralCards while keeping overview sections', async () => {
    const currentGroupNode = makeNode({
      uuid: 'group-a',
      name: 'demo-group-a',
      group: 'GroupA',
      expired_at: '2026-08-20T12:00:00',
    })
    const otherGroupExpiringNode = makeNode({
      uuid: 'group-b',
      name: 'demo-group-b',
      group: 'GroupB',
      expired_at: '2026-06-05T12:00:00',
    })

    const html = await renderToString(
      createSSRApp(NodeGeneralCards, {
        nodes: [currentGroupNode],
        allNodes: [currentGroupNode, otherGroupExpiringNode],
      }).use(pinia),
    )

    expect(html).toContain('即将到期 · 1 个节点')
    expect(html).toContain('最近：demo-group-b（余 4 天）')
    expect(html).toContain('aria-expanded="false"')
    expect(html).toContain('在线节点')
    expect(html).toContain('剩余价值')
  })

  it('keeps summary strip and node card aligned across an expiry boundary when sharing nowMs', async () => {
    const expiredAtMs = new Date(2026, 5, 1, 14, 0, 0).getTime()
    const boundaryNode = makeNode({
      uuid: 'boundary',
      name: 'demo-boundary',
      expired_at: '2026-06-01T14:00:00',
    })

    const beforeMs = expiredAtMs - 60_000
    const beforeSummaryHtml = await renderToString(createSSRApp(NodeExpiringSummary, {
      nodes: [boundaryNode],
      nowMs: beforeMs,
    }))
    const beforeCardHtml = await renderToString(createSSRApp(NodeCard, {
      node: boundaryNode,
      nowMs: beforeMs,
    }).use(pinia))

    expect(beforeSummaryHtml).toContain('最近：demo-boundary（今日到期）')
    expect(beforeCardHtml).toContain('今日到期')
    expect(beforeCardHtml).not.toContain('已过期')

    const afterMs = expiredAtMs + 60_000
    const afterSummaryHtml = await renderToString(createSSRApp(NodeExpiringSummary, {
      nodes: [boundaryNode],
      nowMs: afterMs,
    }))
    const afterCardHtml = await renderToString(createSSRApp(NodeCard, {
      node: boundaryNode,
      nowMs: afterMs,
    }).use(pinia))

    expect(afterSummaryHtml).toContain('已逾期：demo-boundary（已过期）')
    expect(afterCardHtml).toContain('已过期')
    expect(afterCardHtml).not.toContain('今日到期')
  })
})
