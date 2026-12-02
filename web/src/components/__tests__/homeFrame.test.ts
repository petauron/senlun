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
    source: 'provider',
    provider_name: 'Provider A',
    status: 'ready',
    used_bytes: 4,
    limit_bytes: 32,
    up_bytes: null,
    down_bytes: null,
    percentage: 12.5,
    last_success_unix_ms: Date.now(),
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

describe('node card provider traffic', () => {
  beforeEach(() => {
    const store = useNodesStore()
    const external = {
      name: 'Provider A',
      status: 'ok',
      last_success_unix_ms: Date.now(),
      snapshot: {
        used_bytes: 3,
        limit_bytes: 16,
        up_bytes: 1,
        down_bytes: 2,
        fetched_at_unix_ms: Date.now(),
        reset_at: null,
      },
    }
    store.initNodes({
      a: { ...source, external_traffic: external },
    }, {})
  })

  it('renders both amounts and progress bars from the current selection on each fast poll', async () => {
    selectTraffic()
    expect((await renderSource(NodeCard)).match(/4 B\s*\/\s*32B/g)).toHaveLength(2)
    selectTraffic({ used_bytes: 8, limit_bytes: 40, percentage: 20 })
    const current = await renderSource(NodeCard)
    expect(current).toContain('服务商流量 · Provider A')
    expect(current.match(/8 B\s*\/\s*40B/g)).toHaveLength(2)
    expect(current.match(/data-testid="traffic-progress"/g)).toHaveLength(2)
    expect(current.match(/width:\s*20%/g)).toHaveLength(2)
    expect(current).not.toContain('上次值')
    expect(current).not.toMatch(/NaN|Infinity/)

    for (const status of ['stale', 'sync_failed', 'authentication_required'] as const) {
      selectTraffic({ status, used_bytes: 0, percentage: null })
      const stale = await renderSource(NodeCard)
      expect(stale).toContain('上次值')
      expect(stale.match(/0 B\s*\/\s*32B/g)).toHaveLength(2)
    }

    selectTraffic({
      status: 'no_data',
      used_bytes: null,
      limit_bytes: null,
      percentage: null,
    })
    const pending = await renderSource(NodeCard)
    expect(pending).toContain('待同步')
    expect(pending).toContain('暂无服务商流量快照')
    expect(pending).not.toContain('计费已用')
    for (const status of ['unconfigured', 'disabled'] as const) {
      selectTraffic({ status })
      expect(await renderSource(NodeCard)).not.toContain('aria-label="服务商记录流量"')
    }
  })

  it.each([null, 0])('renders fresh zero usage without progress when the provider quota is %s even with client clock skew', async (limit) => {
    selectTraffic({
      status: 'quota_missing',
      used_bytes: 0,
      limit_bytes: limit,
      percentage: null,
      last_success_unix_ms: Date.now() - 91 * 60_000,
    })
    const html = await renderSource(NodeCard)
    expect(html.match(/0 B\s*\/\s*额度未知/g)).toHaveLength(2)
    expect(html).toContain('aria-label="流量额度使用率不可判定"')
    expect(html).not.toContain('data-testid="traffic-progress"')
    expect(html).not.toContain('上次值')
    expect(html).not.toContain('待同步')
  })

  it('uses a generic label when provider_name is omitted and hides old provider data once absent', async () => {
    selectTraffic({ provider_name: 'Provider A' })
    expect(await renderSource(NodeCard)).toContain('服务商流量 · Provider A')
    selectTraffic({ provider_name: 'Provider B', used_bytes: 8, percentage: 25 })
    const switched = await renderSource(NodeCard)
    expect(switched).toContain('服务商流量 · Provider B')
    expect(switched).not.toContain('Provider A')
    expect(switched.match(/8 B\s*\/\s*32B/g)).toHaveLength(2)

    selectTraffic({
      provider_name: undefined,
      status: 'sync_failed',
      used_bytes: 8,
      percentage: null,
    })
    const degraded = await renderSource(NodeCard)
    expect(degraded).toContain('服务商流量 · 服务商')
    expect(degraded).not.toContain('Provider A')
    expect(degraded).not.toContain('Provider B')

    useNodesStore().clearNodeStatus('a')
    const absent = await renderSource(NodeCard)
    expect(absent).not.toContain('aria-label="服务商记录流量"')
    expect(absent).not.toContain('Provider A')
    expect(absent).not.toContain('3 B / 16B')
  })

  it('shows the current selection even before provider metadata arrives', async () => {
    useNodesStore().initNodes({ a: source }, {})
    selectTraffic({
      provider_name: undefined,
      status: 'unlimited',
      limit_bytes: null,
      percentage: null,
    })
    const html = await renderSource(NodeCard)
    expect(html).toContain('服务商流量 · 服务商')
    expect(html.match(/4 B\s*\/\s*∞/g)).toHaveLength(2)
    expect(html).not.toContain('上次值')
  })

  it('retains the independent provider record when the selected source is local', async () => {
    selectTraffic({ source: 'local', used_bytes: 7 })
    const html = await renderSource(NodeCard)
    expect(html).toMatch(/7 B\s*\/\s*32B/)
    expect(html).toMatch(/3 B\s*\/\s*16B/)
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
