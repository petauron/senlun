<script setup lang="ts">
import type { EChartsOption } from 'echarts'
import type { PeerHistory, PeerLatency } from '@/utils/rpc'
import { Icon } from '@iconify/vue'
import { useDocumentVisibility } from '@vueuse/core'
import { computed, ref, shallowRef, useId, watch } from 'vue'
import VChart from 'vue-echarts'
import { CardX } from '@/components/ui/card-x'
import SelectControl from '@/components/ui/SelectControl.vue'
import { useBackgroundSurface } from '@/composables/useBackgroundSurface'
import { useAppStore } from '@/stores/app'
import { getSharedApi } from '@/utils/api'
import { formatPeerFailurePercent, peerHistorySeries } from '@/utils/peerHistory'
import { historyResolutionLabel } from '@/utils/recordHelper'
import '@/utils/echarts'

type StatusTone = 'healthy' | 'warning' | 'danger' | 'info' | 'muted'

interface StatusPresentation {
  label: string
  hint: string
  tone: StatusTone
  icon: string
}

const props = defineProps<{ nodeId: string, hours: number }>()
const peerSelectId = useId()
const rows = shallowRef<PeerLatency[]>([])
const selectedId = ref('')
const history = shallowRef<PeerHistory | null>(null)
const latestState = ref<'loading' | 'ready' | 'error'>('loading')
const historyState = ref<'loading' | 'ready' | 'error'>('loading')

const statusMeta: Record<PeerLatency['status'], StatusPresentation> = {
  ready: {
    label: '正常',
    hint: '最新互测响应正常',
    tone: 'healthy',
    icon: 'lucide:circle-check',
  },
  pending: {
    label: '待采样',
    hint: '等待首个有效互测样本',
    tone: 'info',
    icon: 'lucide:info',
  },
  offline: {
    label: '离线',
    hint: '源节点或对端当前离线',
    tone: 'muted',
    icon: 'lucide:info',
  },
  stale: {
    label: '结果已过期',
    hint: '最近样本已超过有效期',
    tone: 'warning',
    icon: 'lucide:triangle-exclamation-point',
  },
  unconfigured: {
    label: '未配置对端地址',
    hint: '对端未登记可供互测的地址',
    tone: 'muted',
    icon: 'lucide:info',
  },
  unsupported_family: {
    label: '无可用地址族',
    hint: '两端缺少共同的 IPv4 / IPv6 地址族',
    tone: 'muted',
    icon: 'lucide:info',
  },
  timeout: {
    label: '探测超时',
    hint: '最近探测在超时前未收到响应',
    tone: 'danger',
    icon: 'lucide:octagon-x',
  },
  unavailable: {
    label: '探测不可用',
    hint: '探针当前无法发起此类探测，不计入丢包',
    tone: 'warning',
    icon: 'lucide:triangle-exclamation-point',
  },
  failed: {
    label: '探测失败',
    hint: '最近探测未成功完成',
    tone: 'danger',
    icon: 'lucide:octagon-x',
  },
}

const statusToneClasses: Record<StatusTone, string> = {
  healthy: 'border-emerald-500/40 bg-emerald-50 text-emerald-800 dark:border-emerald-500/40 dark:bg-emerald-950/60 dark:text-emerald-300',
  warning: 'border-amber-500/40 bg-amber-50 text-amber-900 dark:border-amber-500/40 dark:bg-amber-950/55 dark:text-amber-300',
  danger: 'border-rose-500/35 bg-rose-50 text-rose-800 dark:border-rose-500/40 dark:bg-rose-950/55 dark:text-rose-300',
  info: 'border-sky-500/35 bg-sky-50 text-sky-800 dark:border-sky-400/35 dark:bg-sky-950/55 dark:text-sky-300',
  muted: 'border-border/80 bg-muted/70 text-foreground/75',
}

const visibility = useDocumentVisibility()
const app = useAppStore()
const { pickSurfaceClass } = useBackgroundSurface()
const numberFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 })

function peerOptionLabel(row: PeerLatency): string {
  if (row.status !== 'ready')
    return `${row.name} · ${statusMeta[row.status].label}`
  return row.latency_ms != null
    ? `${row.name} · ${numberFormat.format(row.latency_ms)} ms`
    : row.name
}

const readyPeerCount = computed(() => rows.value.filter(row => row.status === 'ready').length)
const options = computed(() => rows.value.map(row => ({
  value: row.node_id,
  label: peerOptionLabel(row),
})))
const selected = computed(() => rows.value.find(row => row.node_id === selectedId.value))
const selectedStatus = computed(() => selected.value ? statusMeta[selected.value.status] : null)
const path = (nodeId: string) => `v1/nodes/${encodeURIComponent(nodeId)}/peer-latency`

watch([
  () => props.nodeId,
  visibility,
], ([nodeId, state], [previousId], onCleanup) => {
  if (nodeId !== previousId) {
    rows.value = []
    selectedId.value = ''
    latestState.value = 'loading'
  }
  if (state !== 'visible')
    return
  const controller = new AbortController()
  let timer: number | undefined
  onCleanup(() => {
    controller.abort()
    window.clearTimeout(timer)
  })

  async function refresh() {
    try {
      const result = await getSharedApi().get<PeerLatency[]>(path(nodeId), controller.signal)
      if (controller.signal.aborted)
        return
      rows.value = result
      if (!result.some(row => row.node_id === selectedId.value))
        selectedId.value = result.find(row => row.status === 'ready')?.node_id ?? result[0]?.node_id ?? ''
      latestState.value = 'ready'
    }
    catch {
      if (!controller.signal.aborted)
        latestState.value = 'error'
    }
    finally {
      if (!controller.signal.aborted)
        timer = window.setTimeout(refresh, 30_000)
    }
  }

  void refresh()
}, { immediate: true })

watch([
  () => props.nodeId,
  selectedId,
  () => props.hours,
  visibility,
], ([nodeId, peer, hours, state], previous, onCleanup) => {
  if (nodeId !== previous[0] || peer !== previous[1] || hours !== previous[2]) {
    history.value = null
    historyState.value = 'loading'
  }
  if (!peer || state !== 'visible')
    return
  const controller = new AbortController()
  let timer: number | undefined
  onCleanup(() => {
    controller.abort()
    window.clearTimeout(timer)
  })

  async function refresh() {
    try {
      const query = new URLSearchParams({
        peer,
        hours: String(hours),
      })
      const result = await getSharedApi().get<PeerHistory>(`${path(nodeId)}/history?${query}`, controller.signal)
      if (!controller.signal.aborted) {
        history.value = result
        historyState.value = 'ready'
      }
    }
    catch {
      if (!controller.signal.aborted)
        historyState.value = 'error'
    }
    finally {
      if (!controller.signal.aborted)
        timer = window.setTimeout(refresh, 60_000)
    }
  }

  void refresh()
}, { immediate: true })

const trend = computed(() => {
  if (!history.value)
    return []
  const colors = app.isDark
    ? {
        icmp: { 4: '#34d399', 6: '#38bdf8' },
        tcp: { 4: '#fbbf24', 6: '#a78bfa' },
      }
    : {
        icmp: { 4: '#047857', 6: '#0369a1' },
        tcp: { 4: '#a16207', 6: '#6d28d9' },
      }
  return peerHistorySeries(history.value).map((line) => {
    const ipv6 = line.family === 6
    const isIcmp = line.kind === 'icmp'
    const { counts, ratePercent } = line
    return {
      ...line,
      color: colors[line.kind][line.family],
      stroke: ipv6 ? 'dashed' as const : 'solid' as const,
      metricName: isIcmp ? '丢包率' : '连接失败率',
      rateText: formatPeerFailurePercent(ratePercent),
      rateClass: ratePercent == null
        ? 'border-dashed border-border text-foreground/75'
        : ratePercent === 0
          ? 'border-emerald-500/35 bg-emerald-500/5 text-emerald-800 dark:text-emerald-300'
          : 'border-rose-500/35 bg-rose-500/5 text-rose-800 dark:text-rose-300',
      details: [
        counts.successes > 0 && `成功 ${counts.successes}`,
        counts.timeouts > 0 && `超时 ${counts.timeouts}`,
        counts.failures > 0 && (isIcmp
          ? `发包未确认 ${counts.failures}`
          : `连接失败 ${counts.failures}`),
        counts.unavailable > 0 && `探测不可用 ${counts.unavailable}`,
      ].filter(Boolean).join(' · '),
    }
  })
})

const charts = computed(() => {
  const period = history.value
  const dark = app.isDark
  const textColor = dark ? '#cbd5e1' : '#475569'
  const tooltipText = dark ? '#f4f4f5' : '#18181b'
  const gridColor = dark ? '#334155' : '#e2e8f0'
  const peerName = selected.value?.name ?? '对端节点'
  const metrics = [
    { key: 'latency', title: '互测延迟', empty: '该时段没有成功探测' },
    { key: 'failures', title: 'ICMP 丢包率 / TCP 连接失败率', empty: '该时段没有有效样本' },
  ] as const
  return metrics.map(({ key, title, empty }) => {
    const isRate = key === 'failures'
    const label = `到 ${peerName} 的${title}曲线，缺失时段断开`
    const option: EChartsOption = {
      darkMode: dark,
      animation: false,
      aria: { enabled: true, description: label },
      grid: {
        top: 16,
        right: 16,
        bottom: 34,
        left: 8,
        containLabel: true,
      },
      legend: {
        type: 'scroll',
        bottom: 0,
        textStyle: { color: textColor, fontSize: 11 },
      },
      tooltip: {
        trigger: 'axis',
        confine: true,
        renderMode: 'richText',
        backgroundColor: dark ? '#18181b' : '#ffffff',
        textStyle: { color: tooltipText },
        valueFormatter: (value) => {
          const sample = typeof value === 'number' && Number.isFinite(value)
            ? value
            : null
          if (isRate)
            return formatPeerFailurePercent(sample)
          return sample === null
            ? '无成功样本'
            : `${numberFormat.format(sample)} ms`
        },
      },
      xAxis: {
        type: 'time',
        min: period?.start_unix_ms,
        max: period?.end_unix_ms,
        axisLabel: { color: textColor, hideOverlap: true },
        splitLine: { show: false },
      },
      yAxis: {
        type: 'value',
        min: 0,
        max: isRate ? 100 : undefined,
        interval: isRate ? 25 : undefined,
        axisLabel: {
          color: textColor,
          formatter: isRate ? '{value}%' : '{value} ms',
        },
        splitLine: {
          lineStyle: { color: gridColor, type: 'dashed' },
        },
      },
      series: trend.value.map(line => ({
        name: line.label,
        type: 'line' as const,
        data: line[key],
        connectNulls: false,
        symbol: line.family === 6
          ? 'diamond'
          : 'circle',
        symbolSize: 4,
        itemStyle: { color: line.color },
        lineStyle: { width: 2, type: line.stroke },
      })),
    }
    return {
      key,
      title,
      empty,
      label,
      option,
      hasSamples: trend.value.some(line => line[key].some(([, value]) => value !== null)),
    }
  })
})
</script>

<template>
  <CardX
    class="rounded-xl border-border/60 shadow-none"
    :class="pickSurfaceClass('bg-background/70', 'bg-background/50 backdrop-blur-xl')"
  >
    <template #header>
      <h3 class="text-sm font-semibold text-foreground">
        节点互测
      </h3>
    </template>

    <template v-if="rows.length" #header-extra>
      <span class="rounded-full border border-border/70 bg-muted/60 px-2.5 py-1 text-xs tabular-nums text-foreground/80">
        正常 {{ readyPeerCount }} / {{ rows.length }}
      </span>
    </template>

    <p v-if="latestState === 'loading'" role="status" class="rounded-lg bg-muted/30 p-4 text-sm text-foreground/75">
      正在加载对端节点…
    </p>
    <p v-else-if="latestState === 'error'" role="status" class="mb-3 rounded-lg bg-amber-500/10 p-3 text-sm text-foreground">
      {{ selected ? '互测状态刷新失败，显示上次结果' : '互测状态加载失败' }}
    </p>
    <p v-else-if="!rows.length" role="status" class="rounded-lg bg-muted/30 p-4 text-sm text-foreground/75">
      暂无可选的对端节点
    </p>

    <div v-if="selected && selectedStatus" class="flex min-w-0 flex-col gap-4">
      <div class="flex min-w-0 flex-col gap-3 rounded-lg border border-border/60 bg-muted/30 p-3 lg:flex-row lg:items-center lg:justify-between">
        <div class="flex min-w-0 flex-col gap-1.5 sm:flex-row sm:items-center sm:gap-2.5">
          <label :for="peerSelectId" class="shrink-0 text-xs font-medium text-foreground/75">
            互测对端节点
          </label>
          <div class="min-w-0 w-full sm:min-w-56 sm:max-w-sm [&>button]:w-full [&>button]:cursor-pointer [&>button]:touch-manipulation [&>button>span]:truncate">
            <SelectControl :id="peerSelectId" v-model="selectedId" :options="options" aria-label="互测对端节点" />
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-2 text-sm tabular-nums" aria-live="polite">
          <span
            class="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium leading-5"
            :class="statusToneClasses[selectedStatus.tone]"
            :title="selectedStatus.hint"
          >
            <Icon :icon="selectedStatus.icon" class="size-3.5 shrink-0" aria-hidden="true" />
            {{ selectedStatus.label }}
          </span>
          <span v-if="selected.kind" class="text-xs text-foreground/75">{{ selected.kind.toUpperCase() }}</span>
          <span v-if="selected.family" class="text-xs text-foreground/75">IPv{{ selected.family }}</span>
          <span v-if="selected.latency_ms != null" class="font-semibold">{{ numberFormat.format(selected.latency_ms) }} ms</span>
          <span v-else-if="selected.status === 'unsupported_family'" class="text-xs text-foreground/75">源节点缺少对端所需的地址族，已跳过</span>
        </div>
      </div>

      <p v-if="historyState === 'loading'" role="status" class="rounded-lg bg-muted/30 p-4 text-sm text-foreground/75">
        正在读取互测历史…
      </p>
      <p v-else-if="historyState === 'error'" role="status" class="rounded-lg bg-amber-500/10 p-3 text-sm text-foreground">
        {{ history ? '互测历史刷新失败，显示上次结果' : '互测历史加载失败' }}
      </p>
      <p v-else-if="!trend.length" role="status" class="rounded-lg bg-muted/30 p-4 text-sm text-foreground/75">
        选定时段没有互测样本
      </p>

      <template v-if="history && trend.length">
        <p class="text-xs text-foreground/75">
          <span data-testid="peer-history-resolution">按{{ historyResolutionLabel(history.bucket_ms) }}汇总</span>。探测不可用和 ICMP 未确认发包的样本不计入比率。
        </p>
        <dl class="grid min-w-0 grid-cols-1 gap-2.5 tabular-nums sm:grid-cols-2 xl:grid-cols-4">
          <div v-for="line in trend" :key="line.label" class="min-w-0 rounded-lg border px-3 py-2.5" :class="line.rateClass">
            <dt class="flex items-center gap-2 text-xs font-medium text-foreground/80">
              <span
                class="w-3.5 shrink-0"
                :style="{ borderTop: `2px ${line.stroke} ${line.color}` }"
                aria-hidden="true"
              />
              {{ line.label }} {{ line.metricName }}
            </dt>
            <dd class="py-0.5 text-lg font-semibold">
              {{ line.rateText }}
            </dd>
            <dd v-if="line.details" class="text-xs text-foreground/75">
              {{ line.details }}
            </dd>
          </div>
        </dl>

        <div class="grid min-w-0 gap-4 lg:grid-cols-2">
          <section v-for="chart in charts" :key="chart.key" class="min-w-0 rounded-lg border border-border/60 bg-background/55 p-3">
            <h4 class="mb-2 text-sm font-semibold text-foreground">
              {{ chart.title }}
            </h4>
            <VChart
              v-if="chart.hasSamples"
              :key="app.resolvedThemeMode"
              class="h-56 w-full sm:h-64"
              :option="chart.option"
              :aria-label="chart.label"
              autoresize
            />
            <p v-else class="flex min-h-56 items-center justify-center rounded-md border border-dashed border-border/70 p-4 text-center text-sm text-foreground/75 sm:min-h-64">
              {{ chart.empty }}
            </p>
          </section>
        </div>
      </template>
    </div>
  </CardX>
</template>
