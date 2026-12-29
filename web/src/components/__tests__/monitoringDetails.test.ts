import type { Client, NodeProbe, NodeStatus, SelectedTraffic } from '@/utils/rpc'
import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createSSRApp, reactive } from 'vue'
import { renderToString } from 'vue/server-renderer'
import NodeNetworkControls from '@/components/NodeNetworkControls.vue'
import NodeProbeSummary from '@/components/NodeProbeSummary.vue'
import { useAuthStore } from '@/stores/auth'
import { useNodesStore } from '@/stores/nodes'
import InstanceDetail from '@/views/InstanceDetail.vue'

const routeState = reactive({
  params: { id: '00000000-0000-4000-8000-000000000601' },
})

vi.mock('vue-router', () => ({
  useRoute: () => routeState,
  useRouter: () => ({
    push: vi.fn(),
  }),
}))

vi.mock('@/stores/app', () => ({
  useAppStore: () => ({
    isDark: false,
    publicSettings: { dailyExchangeRates: false },
    getHomeProbeIPVersion: () => 'ipv4',
  }),
}))

vi.mock('@/components/LoadChart.vue', () => ({
  __esModule: true,
  default: () => null,
}))

vi.mock('@/components/ProbeHistory.vue', () => ({
  __esModule: true,
  default: () => null,
}))

vi.mock('@/utils/vueHelpers', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/utils/vueHelpers')>()
  const { ref } = await import('vue')
  return {
    ...actual,
    useNow: () => ref(new Date(2026, 5, 1, 12, 0, 0)),
  }
})

const NODE_UUID = '00000000-0000-4000-8000-000000000601'

function makeClient(overrides: Partial<Client> = {}): Client {
  return {
    uuid: NODE_UUID,
    name: 'detail-node',
    cpu_name: 'vCPU',
    virtualization: 'kvm',
    arch: 'x86_64',
    cpu_cores: 2,
    os: 'Linux',
    kernel_version: '6.8.0',
    region: 'SG',
    public_remark: '',
    mem_total: 2048,
    swap_total: 0,
    disk_total: 40960,
    weight: 1,
    price: 10,
    billing_cycle: 30,
    auto_renewal: false,
    currency: 'USD',
    expired_at: '',
    group: 'Core',
    tags: '',
    hidden: false,
    traffic_limit: 32,
    traffic_limit_type: 'sum',
    created_at: '',
    updated_at: '',
    ...overrides,
  }
}

let pinia: ReturnType<typeof createPinia>

function makeLiveStatus(selection?: SelectedTraffic): NodeStatus {
  return {
    selected_traffic: selection,
    time: '2026-06-01T12:00:00Z',
    cpu: 10,
    gpu: null,
    ram: 512,
    swap: 0,
    load: 0.2,
    load5: 0.1,
    load15: 0.1,
    temp: null,
    disk: 4096,
    net_in: 128,
    net_out: 64,
    net_total_up: 0,
    net_total_down: 0,
    process: 42,
    connections: 8,
    connections_udp: 2,
    online: true,
    uptime: 3600,
  }
}

function renderCurrentDetail() {
  return renderToString(createSSRApp(InstanceDetail).use(pinia))
}

beforeEach(() => {
  pinia = createPinia()
  setActivePinia(pinia)
  routeState.params.id = NODE_UUID
})

describe('node probe summary compact list view', () => {
  it('reuses home probe selection for non-carrier task names instead of rendering empty carrier slots', async () => {
    const probes: NodeProbe[] = [
      {
        id: 'cf',
        name: 'Cloudflare',
        kind: 'icmp',
        samples: 5,
        avg_latency_ms: 24,
        loss_percent: 0,
        points: [
          {
            bucket: 9,
            time: 1_700_000_000_000,
            latency: 24,
            loss: 0,
            samples: 5,
          },
        ],
      },
      {
        id: 'tyo',
        name: 'Tokyo TCP',
        kind: 'tcp',
        samples: 5,
        avg_latency_ms: 48,
        loss_percent: 0,
        points: [
          {
            bucket: 9,
            time: 1_700_000_000_000,
            latency: 48,
            loss: 0,
            samples: 5,
          },
        ],
      },
    ]

    const html = await renderToString(createSSRApp(NodeProbeSummary, {
      probes,
      compact: true,
      ipVersion: 'ipv4',
    }))

    expect(html).toContain('title="Cloudflare"')
    expect(html).toContain('>C<')
    expect(html).toContain('Cloudflare · 最近 1 小时平均延迟 24 ms')
    expect(html).toContain('title="Tokyo TCP"')
    expect(html).toContain('>T<')
    expect(html).toContain('Tokyo TCP · 最近 1 小时平均延迟 48 ms')
    expect(html).toContain('title="未配置 V4"')
    expect(html).toContain('>—<')
    expect(html).not.toContain('>电<')
    expect(html).not.toContain('>联<')
    expect(html).not.toContain('>移<')
  })
})

describe('node network controls pending capability', () => {
  it('shows pending capability guidance instead of asking to upgrade the agent', async () => {
    const auth = useAuthStore(pinia)
    auth.status = {
      initialized: true,
      logged_in: true,
      username: 'admin',
      csrf_token: 'csrf',
      totp_enabled: false,
      oauth_enabled: false,
      oauth_totp_required: false,
    }
    const store = useNodesStore(pinia)
    store.initNodes({
      [NODE_UUID]: makeClient({
        ipv4: '198.51.100.61',
        return_route_capability: 'pending',
      }),
    }, {
      [NODE_UUID]: {
        time: '2026-06-01T12:00:00Z',
        cpu: 0,
        gpu: null,
        ram: 0,
        swap: 0,
        load: 0,
        load5: 0,
        load15: 0,
        temp: null,
        disk: 0,
        net_in: 0,
        net_out: 0,
        net_total_up: 0,
        net_total_down: 0,
        process: null,
        connections: null,
        connections_udp: null,
        online: true,
        uptime: 100,
      },
    })
    const node = store.nodesByUuid.get(NODE_UUID)!
    const html = await renderToString(createSSRApp(NodeNetworkControls, { node }).use(pinia))

    expect(html).toContain('title="等待探针上报能力"')
    expect(html).not.toContain('请先更新')
  })

  it('omits IP score refresh wording from network control hint when IP lookup is disabled', async () => {
    const auth = useAuthStore(pinia)
    auth.status = {
      initialized: true,
      logged_in: true,
      username: 'admin',
      csrf_token: 'csrf',
      totp_enabled: false,
      oauth_enabled: false,
      oauth_totp_required: false,
    }
    const store = useNodesStore(pinia)
    store.initNodes({
      [NODE_UUID]: makeClient({
        ipv4: '198.51.100.61',
        ip_scores: undefined,
        return_route_capability: 'ready',
      }),
    }, {
      [NODE_UUID]: makeLiveStatus(),
    })
    const node = store.nodesByUuid.get(NODE_UUID)!
    const disabledHtml = await renderToString(createSSRApp(NodeNetworkControls, { node }).use(pinia))
    expect(disabledHtml).toContain('title="检测当前网络版本的上海三网回程"')
    expect(disabledHtml).not.toContain('并更新 IP 评分')

    node.ip_scores = []
    const enabledHtml = await renderToString(createSSRApp(NodeNetworkControls, { node }).use(pinia))
    expect(enabledHtml).toContain('title="检测当前网络版本的上海三网回程，并更新 IP 评分"')
  })
})

describe('instance detail selected_traffic rendering', () => {
  it('transitions the same node across ready, no_data, zero-limit no_data, and unlimited using status-side selected_traffic', async () => {
    const store = useNodesStore(pinia)
    store.initNodes({
      [NODE_UUID]: makeClient({ selected_traffic: undefined }),
    }, {
      [NODE_UUID]: makeLiveStatus({
        source: 'local',
        status: 'ready',
        used_bytes: 12,
        limit_bytes: 32,
        up_bytes: 4,
        down_bytes: 8,
        percentage: 37.5,
      }),
    })
    store.setDetailState({ uuid: NODE_UUID, status: 'ready' })

    const readyHtml = await renderCurrentDetail()
    expect(readyHtml).toContain('data-testid="detail-traffic-progress"')
    expect(readyHtml).toContain('12 B / 32B')
    expect(readyHtml).toContain('4 B / 8 B')
    expect(readyHtml).not.toContain('data-testid="detail-traffic-status"')

    store.updateNodeStatuses({
      [NODE_UUID]: makeLiveStatus({
        source: 'local',
        status: 'no_data',
        used_bytes: null,
        limit_bytes: 32,
        up_bytes: null,
        down_bytes: null,
        percentage: null,
      }),
    })
    const noDataHtml = await renderCurrentDetail()
    expect(noDataHtml).not.toContain('data-testid="detail-traffic-progress"')
    expect(noDataHtml).toContain('暂无用量 / 32B')
    expect(noDataHtml).not.toContain('0 B / 32B')
    expect(noDataHtml).toContain('-- / --')
    expect(noDataHtml).toContain('尚无本周期本地采样')

    store.updateNodeStatuses({
      [NODE_UUID]: makeLiveStatus({
        source: 'local',
        status: 'no_data',
        used_bytes: null,
        limit_bytes: 0,
        up_bytes: null,
        down_bytes: null,
        percentage: null,
      }),
    })
    const zeroLimitNoDataHtml = await renderCurrentDetail()
    expect(zeroLimitNoDataHtml).not.toContain('data-testid="detail-traffic-progress"')
    expect(zeroLimitNoDataHtml).toContain('暂无用量 / ∞')
    expect(zeroLimitNoDataHtml).toContain('-- / --')
    expect(zeroLimitNoDataHtml).toContain('尚无本周期本地采样')

    store.updateNodeStatuses({
      [NODE_UUID]: makeLiveStatus({
        source: 'local',
        status: 'unlimited',
        used_bytes: 12,
        limit_bytes: 0,
        up_bytes: 4,
        down_bytes: 8,
        percentage: null,
      }),
    })
    const unlimitedHtml = await renderCurrentDetail()
    expect(unlimitedHtml).not.toContain('data-testid="detail-traffic-progress"')
    expect(unlimitedHtml).toContain('12 B / ∞')
    expect(unlimitedHtml).toContain('4 B / 8 B')
    expect(unlimitedHtml).toContain('本地未设额度')
  })
})
