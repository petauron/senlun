import type { Client, NodeStatus, SelectedTraffic } from '@/utils/rpc'
import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { computed, createSSRApp, effectScope, nextTick, reactive, ref } from 'vue'
import { renderToString } from 'vue/server-renderer'
import NodeCard from '@/components/NodeCard.vue'
import NodeProbePanel from '@/components/NodeProbePanel.vue'
import { useRegionTraffic } from '@/composables/useRegionTraffic'
import { useNodesStore } from '@/stores/nodes'

const appSettings = reactive({
  isDark: false,
  lang: 'zh-CN',
  getHomeProbeIPVersion: () => 'ipv4',
})
vi.mock('@/stores/app', () => ({
  useAppStore: () => appSettings,
}))
vi.mock('vue-router', () => ({
  useRouter: () => ({}),
  RouterLink: () => null,
}))
vi.mock('@/components/NodeProbeSummary.vue', () => ({
  default: () => null,
}))

const source: Client = {
  uuid: 'a',
  name: 'source',
  cpu_name: '',
  virtualization: '',
  arch: '',
  cpu_cores: 1,
  os: 'Linux',
  kernel_version: '',
  region: 'SG',
  public_remark: '',
  mem_total: 0,
  swap_total: 0,
  disk_total: 0,
  weight: 1,
  price: 0,
  billing_cycle: 30,
  auto_renewal: false,
  currency: 'USD',
  expired_at: '',
  group: 'First',
  tags: '',
  hidden: false,
  traffic_limit: 0,
  traffic_limit_type: 'sum',
  created_at: '',
  updated_at: '',
}
const target = {
  ...source,
  uuid: 'b',
  name: 'target',
  group: 'Second',
}

function update(uuid: string, fields: Partial<NodeStatus>) {
  const store = useNodesStore()
  const status = {
    ...store.nodesByUuid.get(uuid)!,
    ...fields,
  }
  store.updateNodeStatuses({ [uuid]: status })
}

function selectTraffic(overrides: Partial<SelectedTraffic> = {}) {
  const selection: SelectedTraffic = {
    source: 'local',
    status: 'ready',
    used_bytes: 4,
    limit_bytes: 32,
    up_bytes: 1,
    down_bytes: 3,
    percentage: 12.5,
    last_success_unix_ms: null,
    reset_at: null,
    ...overrides,
  }
  update('a', { selected_traffic: selection })
}

let pinia: ReturnType<typeof createPinia>

function renderSource(component: typeof NodeCard | typeof NodeProbePanel) {
  const node = useNodesStore(pinia).nodesByUuid.get('a')!
  return renderToString(createSSRApp(component, { node }).use(pinia))
}

beforeEach(() => {
  pinia = createPinia()
  setActivePinia(pinia)
  appSettings.isDark = false
})

describe('region traffic and map options', () => {
  it('keeps the chart option within a band while rates and selected rows follow every frame', async () => {
    const store = useNodesStore()
    const other = {
      ...source,
      uuid: 'c',
      region: 'JP',
      group: 'Third',
    }
    store.initNodes({ b: target, a: source, c: other }, {})
    update('a', { online: true, net_out: 10 })
    update('b', { online: true, net_out: 10 })
    const scope = effectScope()
    try {
      const mapName = ref('world')
      const group = ref('all')
      const displayed = computed(() => store.homeNodes.filter(node => group.value === 'all' || node.group === group.value))
      const map = scope.run(() => useRegionTraffic(displayed, mapName))!
      map.selectRegion('SG')
      const first = map.chartOption.value
      expect(map.formatRate(map.rateFor('SG').up)).toBe('20 B/s')
      expect(map.detailNodes.value.map(node => node.uuid)).toEqual(['a', 'b'])

      update('b', { net_out: 20 })
      await nextTick()
      expect(map.chartOption.value).toBe(first)
      expect(map.formatRate(map.rateFor('SG').up)).toBe('30 B/s')
      expect(map.selected.value).toBe('SG')
      expect(map.detailNodes.value.map(node => node.uuid)).toEqual(['b', 'a'])

      update('a', { net_in: 32 * 1024 })
      await nextTick()
      const nextBand = map.chartOption.value
      expect(nextBand).not.toBe(first)
      expect(nextBand.animationDurationUpdate).toBe(300)
      expect(map.formatRate(map.rateFor('SG').down)).toBe('32 KB/s')
      expect(map.detail.value?.code).toBe('SG')
      expect(map.detailNodes.value.map(node => node.uuid)).toEqual(['a', 'b'])

      appSettings.isDark = true
      await nextTick()
      const dark = map.chartOption.value
      expect(dark).not.toBe(nextBand)
      mapName.value = 'another-map'
      await nextTick()
      expect(map.chartOption.value).not.toBe(dark)

      group.value = 'Third'
      await nextTick()
      expect(map.selected.value).toBe('')
      group.value = 'all'
      await nextTick()
      expect(map.detail.value).toBeUndefined()
    }
    finally {
      scope.stop()
    }
  })
})

describe('node card local traffic', () => {
  beforeEach(() => {
    const store = useNodesStore()
    store.initNodes({ a: source }, {})
  })

  it('renders local amounts and progress bars on each fast poll', async () => {
    selectTraffic()
    expect(await renderSource(NodeCard)).toMatch(/4 B\s*\/\s*32B/)
    selectTraffic({ used_bytes: 8, limit_bytes: 40, percentage: 20 })
    const current = await renderSource(NodeCard)
    expect(current).toMatch(/8 B\s*\/\s*40B/)
    expect(current.match(/data-testid="traffic-progress"/g)).toHaveLength(1)
    expect(current).toMatch(/width:\s*20%/)
    expect(current).not.toContain('aria-label="服务商记录流量"')
    expect(current).not.toMatch(/NaN|Infinity/)

    selectTraffic({
      status: 'no_data',
      used_bytes: null,
      limit_bytes: 32,
      up_bytes: null,
      down_bytes: null,
      percentage: null,
    })
    const pending = await renderSource(NodeCard)
    expect(pending).toContain('尚无本周期本地采样')
    expect(pending).toContain('aria-label="流量额度使用率不可判定"')
    expect(pending).not.toContain('data-testid="traffic-progress"')
  })

  it('renders unlimited local traffic without a progress bar', async () => {
    selectTraffic({
      status: 'unlimited',
      limit_bytes: 0,
      percentage: null,
    })
    const html = await renderSource(NodeCard)
    expect(html).toMatch(/4 B\s*\/\s*∞/)
    expect(html).toContain('本地未设额度')
    expect(html).not.toContain('data-testid="traffic-progress"')
  })
})

describe('node probe panel peer status', () => {
  it('keeps a live cross-group peer and removes offline and detail-only peers', async () => {
    const store = useNodesStore()
    const client: Client = {
      ...source,
      peer_latency: {
        node_id: 'b',
        name: 'target',
        kind: 'tcp',
        family: 4,
        status: 'ready',
        latency_ms: 17,
        expires_at_unix_ms: Date.now() + 60_000,
      },
    }
    store.upsertNode('a', client, null)
    update('a', { online: true })
    expect(store.dashboardReady).toBe(false)
    expect(await renderSource(NodeProbePanel)).toContain('17 ms')

    store.initNodes({ a: client, b: target }, {})
    update('a', { online: true })
    update('b', { online: true })
    expect(await renderSource(NodeProbePanel)).toContain('17 ms')
    store.clearNodeStatus('b')
    expect(await renderSource(NodeProbePanel)).toContain('暂无有效结果')

    store.initNodes({ a: client }, {})
    update('a', { online: true })
    store.upsertNode('b', target, null)
    update('b', { online: true })
    expect(store.nodesByUuid.get('b')?.online).toBe(true)
    expect(store.homeNodesByUuid.has('b')).toBe(false)
    expect(await renderSource(NodeProbePanel)).toContain('暂无有效结果')
  })
})

describe('node card IP classification badge', () => {
  it('renders a compact classification pill for known IP types and omits it when unknown', async () => {
    const store = useNodesStore()
    const baseClient: Client = {
      ...source,
      ip_scores: [
        {
          family: 4,
          score: 88,
          provider: 'Net.Coffee',
          updated_at_unix_ms: 1_800_000_000_000,
          classification: {
            type: 'broadcast',
            label: '广播 IP',
            geolocated_country_code: 'JP',
            registered_country_code: 'US',
            source: 'country_comparison',
          },
        },
      ],
    }
    store.initNodes({ a: baseClient }, {})
    const broadcastHtml = await renderSource(NodeCard)
    expect(broadcastHtml).toContain('ip-classification-flag')
    expect(broadcastHtml).toContain('>广播<')
    expect(broadcastHtml).toContain('广播 IP')

    const unknownClient: Client = {
      ...source,
      ip_scores: [
        {
          family: 4,
          score: 88,
          provider: 'Net.Coffee',
          updated_at_unix_ms: 1_800_000_000_000,
          classification: {
            type: 'unknown',
            label: '未知',
            geolocated_country_code: 'SG',
            registered_country_code: null,
            source: 'unavailable',
          },
        },
      ],
    }
    store.initNodes({ a: unknownClient }, {})
    const unknownHtml = await renderSource(NodeCard)
    expect(unknownHtml).not.toContain('ip-classification-flag')
  })
})
