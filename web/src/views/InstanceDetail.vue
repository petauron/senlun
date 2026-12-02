<script setup lang="ts">
import type { InstanceBillingCard } from '@/utils/instanceBilling'
import { Icon } from '@iconify/vue'
import { useNow } from '@vueuse/core'
import { computed, defineAsyncComponent, onMounted, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import NodeBandwidthBadge from '@/components/NodeBandwidthBadge.vue'
import NodeIpScores from '@/components/NodeIpScores.vue'
import NodeNetworkControls from '@/components/NodeNetworkControls.vue'
import NodeReturnRoutes from '@/components/NodeReturnRoutes.vue'
import NodeUnlockSummary from '@/components/NodeUnlockSummary.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { CardX } from '@/components/ui/card-x'
import { Empty } from '@/components/ui/empty'
import { Spinner } from '@/components/ui/spinner'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { useBackgroundSurface } from '@/composables/useBackgroundSurface'
import { useExchangeRates } from '@/composables/useExchangeRates'
import { useNodeFormatters } from '@/composables/useNodeFormatters'
import { useAppStore } from '@/stores/app'
import { useNodesStore } from '@/stores/nodes'
import {
  DETAIL_HISTORY_HOURS,
  DETAIL_RANGE_TAB_PILL,
  DETAIL_RANGE_TAB_TRIGGER,
  DETAIL_RANGE_TABS_LIST_BLUR,
  DETAIL_RANGE_TABS_LIST_PLAIN,
} from '@/utils/detailTabs'
import { getStoredFinanceCurrency } from '@/utils/financeHelper'
import { formatDateTime, formatTrafficQuota } from '@/utils/helper'
import { getInitManager, UUID_PATTERN } from '@/utils/init'
import { buildInstanceBillingCards } from '@/utils/instanceBilling'
import { getTrafficUsed } from '@/utils/nodeHelpers'
import { getOSImage, getOSName } from '@/utils/osImageHelper'
import { getFlagSrc, getRegionDisplayName } from '@/utils/regionHelper'

const LoadChart = defineAsyncComponent(() => import('@/components/LoadChart.vue'))
const ProbeHistory = defineAsyncComponent(() => import('@/components/ProbeHistory.vue'))
const PeerLatencyPanel = defineAsyncComponent(() => import('@/components/PeerLatencyPanel.vue'))

const route = useRoute()
const router = useRouter()

const { pickSurfaceClass } = useBackgroundSurface()
const nodesStore = useNodesStore()
const { formatBytes, formatBytesPerSecond, formatUptime } = useNodeFormatters()
const { rates } = useExchangeRates()
const now = useNow({ interval: 60000 })
const selectedCurrency = getStoredFinanceCurrency()
const appStore = useAppStore()
const selectedHours = ref<number>()
const historyHours = computed(() => {
  if (selectedHours.value !== undefined)
    return selectedHours.value
  const settings = appStore.publicSettings
  const configured = settings?.theme_settings?.pingChartDefaultHours
  const retention = Math.min(settings?.ping_record_preserve_time ?? 168, settings?.record_preserve_time ?? 168)
  return typeof configured === 'number' && DETAIL_HISTORY_HOURS.includes(configured) && configured <= retention
    ? configured
    : 1
})
onMounted(() => {
  window.scrollTo({ top: 0, behavior: 'instant' })
})

const uuid = computed(() => String(route.params.id ?? ''))
const data = computed(() => nodesStore.nodesByUuid.get(uuid.value))
const detailStatus = computed(() => {
  if (!UUID_PATTERN.test(uuid.value))
    return 'missing'
  return nodesStore.detailState?.uuid === uuid.value
    ? nodesStore.detailState.status
    : 'loading'
})

interface InfoItem {
  label: string
  value: string | undefined
  icon?: string
}

const LINUX_DISTRO = /^Linux \((.+)\)$/

const metricCards = computed<InstanceBillingCard[]>(() => {
  if (!data.value)
    return []

  return buildInstanceBillingCards(
    data.value,
    rates.value,
    selectedCurrency,
    now.value.getTime(),
  )
})

function displayArchitecture(arch: string | undefined): string {
  if (!arch)
    return '-'
  return arch === 'x86_64'
    ? 'amd64'
    : arch
}

function displayKernelVersion(kernel: string | undefined): string {
  if (!kernel)
    return '-'
  return kernel.startsWith('Linux ')
    ? kernel.slice(6)
    : kernel
}

function displayOperatingSystem(os: string | undefined): string {
  if (!os)
    return '-'
  const linuxDistro = LINUX_DISTRO.exec(os)
  return linuxDistro?.[1] ?? os
}

const hardwareInfo = computed<InfoItem[]>(() => [
  {
    label: 'CPU',
    value: data.value
      ? `${data.value.cpu_name} (x${data.value.cpu_cores})`
      : '-',
    icon: 'icon-park-outline:cpu',
  },
  {
    label: '架构',
    value: displayArchitecture(data.value?.arch),
    icon: 'icon-park-outline:application-two',
  },
  { label: '虚拟化', value: data.value?.virtualization || '未知', icon: 'icon-park-outline:server' },
  { label: 'GPU', value: data.value?.gpu_name || '-', icon: 'icon-park-outline:video-one' },
])

const systemInfo = computed<InfoItem[]>(() => [
  {
    label: '操作系统',
    value: displayOperatingSystem(data.value?.os),
    icon: 'icon-park-outline:computer',
  },
  {
    label: '内核版本',
    value: displayKernelVersion(data.value?.kernel_version),
    icon: 'icon-park-outline:code',
  },
  {
    label: '运行时间',
    value: formatUptime(data.value?.uptime ?? 0, 'minute'),
    icon: 'icon-park-outline:timer',
  },
  {
    label: '最后上报',
    value: formatDateTime(data.value?.time),
    icon: 'icon-park-outline:time',
  },
])

const storageInfo = computed<InfoItem[]>(() => [
  {
    label: '内存',
    value: formatBytes(data.value?.mem_total ?? 0),
    icon: 'icon-park-outline:memory',
  },
  {
    label: '内存交换',
    value: formatBytes(data.value?.swap_total ?? 0),
    icon: 'icon-park-outline:switch',
  },
  {
    label: '硬盘',
    value: formatBytes(data.value?.disk_total ?? 0),
    icon: 'icon-park-outline:hard-disk',
  },
])

const trafficUsed = computed(() => {
  if (!data.value)
    return 0
  return getTrafficUsed(data.value)
})

const hasTrafficLimit = computed(() => (data.value?.traffic_limit ?? 0) > 0)

const trafficUsedPercentage = computed(() => {
  const trafficLimit = data.value?.traffic_limit ?? 0
  if (trafficLimit <= 0)
    return 0

  return Math.min((trafficUsed.value / trafficLimit) * 100, 100)
})

const trafficUsageText = computed(() => {
  if (!hasTrafficLimit.value)
    return '无限流量'

  return `${formatBytes(trafficUsed.value)} / ${formatTrafficQuota(data.value?.traffic_limit ?? 0)}`
})

const trafficProgressStyle = computed(() => ({
  width: `${trafficUsedPercentage.value}%`,
}))
</script>

<template>
  <div class="instance-detail space-y-4 pb-6">
    <div v-if="!data" class="p-4">
      <CardX
        class="border-none transition-all rounded-md"
        :class="pickSurfaceClass('bg-background/60 hover:bg-background', 'bg-background/50 hover:bg-background backdrop-blur-xs')"
      >
        <Empty v-if="detailStatus === 'error'" description="节点详情加载失败">
          <template #extra>
            <Button @click="getInitManager()?.requestFullRefresh()">
              重试
            </Button>
          </template>
        </Empty>
        <Empty v-else-if="detailStatus === 'missing'" description="节点不存在或已被删除">
          <template #extra>
            <Button @click="router.push('/')">
              返回首页
            </Button>
          </template>
        </Empty>
        <Spinner v-else class="min-h-32" description="正在加载节点详情" role="status" />
      </CardX>
    </div>

    <template v-else>
      <div class="px-4 flex flex-wrap items-center gap-x-3 gap-y-2">
        <Button
          variant="ghost" size="icon-sm" aria-label="返回节点列表"
          class="size-11 shrink-0 cursor-pointer touch-manipulation rounded-lg border border-border/50 sm:size-8"
          :class="pickSurfaceClass('bg-background/70 hover:bg-background', 'bg-background/50 hover:bg-background backdrop-blur-xs')"
          @click="router.push('/')"
        >
          <Icon icon="tabler:arrow-left" :width="16" :height="16" aria-hidden="true" />
        </Button>
        <div class="flex min-w-0 items-center gap-2">
          <img
            :src="getFlagSrc(data.region)" :alt="getRegionDisplayName(data.region)"
            class="size-6 shrink-0"
          >
          <h1 class="min-w-0 wrap-anywhere text-lg font-bold tracking-tight text-foreground sm:text-xl">
            {{ data.name }}
          </h1>
        </div>
        <Badge :variant="data.online ? 'default' : 'destructive'" class="text-xs !rounded">
          {{ data.online ? '在线' : '离线' }}
        </Badge>
        <NodeIpScores :node="data" :show-china-badge="false" />
        <NodeUnlockSummary :node="data" mode="badge" />
      </div>
      <div class="px-4">
        <div
          class="max-w-md rounded-xl border border-border/60 px-3 py-2 transition-colors"
          :class="pickSurfaceClass('bg-background/60', 'bg-background/50 backdrop-blur-xs')"
        >
          <NodeNetworkControls :node="data" mobile-touch-target />
          <NodeReturnRoutes :node="data" />
        </div>
      </div>
      <NodeUnlockSummary :node="data" mode="panel" />

      <div class="px-4 grid grid-cols-2 gap-4 lg:grid-cols-4">
        <CardX
          v-for="item in metricCards" :key="item.label" hoverable size="small"
          class="group h-full border-none transition-all rounded-md"
          :class="pickSurfaceClass('bg-background/60 hover:bg-background', 'bg-background/50 hover:bg-background backdrop-blur-xs')"
          content-class="h-full !p-3"
        >
          <div class="flex h-full min-h-10 md:min-h-18 flex-col justify-between gap-3">
            <div class="flex items-center justify-between gap-2">
              <span class="text-xs font-medium tracking-wider text-foreground/75">{{ item.label }}</span>
              <Icon
                :icon="item.icon" :width="20" :height="20" aria-hidden="true"
                class="text-slate-500/25 transition-colors group-hover:text-slate-500"
              />
            </div>
            <div class="min-w-0 space-y-1">
              <div
                class="flex min-w-0 items-baseline gap-1 truncate font-semibold leading-none tabular-nums"
                :class="item.valueClass"
              >
                <span class="truncate text-base sm:text-2xl">{{ item.value }}</span>
                <span v-if="item.unit" class="shrink-0 text-[11px] font-medium text-foreground/75 sm:text-xs">
                  {{ item.unit }}
                </span>
              </div>
            </div>
          </div>
        </CardX>
      </div>

      <div class="px-4 gap-4 grid grid-cols-1 lg:grid-cols-2">
        <CardX
          title="硬件信息" size="small"
          class="group h-full border-none transition-all rounded-md"
          :class="pickSurfaceClass('bg-background/60 hover:bg-background', 'bg-background/50 hover:bg-background backdrop-blur-xs')"
        >
          <div class="gap-3 grid grid-cols-3">
            <div
              v-for="(item, index) in hardwareInfo" :key="item.label"
              class="min-w-0 flex flex-col gap-1 rounded-sm bg-slate-500/5 p-2" :class="!index && 'col-span-3'"
            >
              <div class="flex gap-1 items-center text-foreground/75">
                <Icon v-if="item.icon" :icon="item.icon" :width="14" :height="14" aria-hidden="true" />
                <span class="text-xs sm:text-sm">{{ item.label }}</span>
              </div>
              <span class="text-xs sm:text-sm wrap-anywhere">{{ item.value }}</span>
            </div>
          </div>
        </CardX>

        <CardX
          title="系统信息" size="small"
          class="group h-full border-none transition-all rounded-md"
          :class="pickSurfaceClass('bg-background/60 hover:bg-background', 'bg-background/50 hover:bg-background backdrop-blur-xs')"
        >
          <div class="gap-3 grid grid-cols-1 sm:grid-cols-2">
            <div
              v-for="item in systemInfo" :key="item.label"
              class="min-w-0 flex flex-col gap-1 rounded-sm bg-slate-500/5 p-2"
            >
              <div class="flex gap-1 items-center text-foreground/75">
                <Icon v-if="item.icon" :icon="item.icon" :width="14" :height="14" aria-hidden="true" />
                <span class="text-xs sm:text-sm">{{ item.label }}</span>
              </div>
              <div class="flex min-w-0 gap-2 items-center">
                <img
                  v-if="item.label === '操作系统'" :src="getOSImage(data.os)" :alt="getOSName(data.os)"
                  class="size-5 shrink-0"
                >
                <span class="text-xs sm:text-sm tabular-nums wrap-anywhere">
                  {{ item.value }}
                </span>
              </div>
            </div>
          </div>
        </CardX>

        <CardX
          title="存储信息" size="small"
          class="group h-full border-none transition-all rounded-md"
          :class="pickSurfaceClass('bg-background/60 hover:bg-background', 'bg-background/50 hover:bg-background backdrop-blur-xs')"
        >
          <div class="gap-3 grid grid-cols-3">
            <div
              v-for="item in storageInfo" :key="item.label"
              class="min-w-0 flex flex-col gap-1 rounded-sm bg-slate-500/5 p-2"
            >
              <div class="flex gap-1 items-center text-foreground/75">
                <Icon v-if="item.icon" :icon="item.icon" :width="14" :height="14" aria-hidden="true" />
                <span class="text-xs sm:text-sm">{{ item.label }}</span>
              </div>
              <span class="text-xs sm:text-sm tabular-nums wrap-anywhere">{{ item.value }}</span>
            </div>
          </div>
        </CardX>

        <CardX
          title="网络信息" size="small"
          class="group h-full border-none transition-all rounded-md"
          :class="pickSurfaceClass('bg-background/60 hover:bg-background', 'bg-background/50 hover:bg-background backdrop-blur-xs')"
          content-class="pt-0"
        >
          <div class="gap-3 grid grid-cols-1 sm:grid-cols-2">
            <div class="relative min-w-0 overflow-hidden rounded-sm bg-slate-500/5 p-2">
              <div
                v-if="hasTrafficLimit"
                class="absolute inset-y-0 left-0 rounded-sm bg-primary/10 pointer-events-none transition-[width] duration-300 ease-out"
                :style="trafficProgressStyle"
              />
              <div class="relative flex flex-col gap-1.5">
                <div class="flex gap-1 items-center text-foreground/75">
                  <Icon icon="icon-park-outline:transfer-data" :width="14" :height="14" aria-hidden="true" />
                  <span class="text-xs sm:text-sm">本地网卡流量</span>
                  <div class="flex-1" />
                  <span class="hidden sm:block text-[11px] font-medium tabular-nums text-foreground/70">{{
                    formatBytes(data?.net_total_up ?? 0) }} / {{ formatBytes(data?.net_total_down ?? 0) }}</span>
                </div>
                <span class="text-xs sm:text-sm tabular-nums wrap-anywhere">
                  {{ trafficUsageText }}
                </span>
              </div>
            </div>
            <div class="min-w-0 flex flex-col gap-1 rounded-sm bg-slate-500/5 p-2">
              <div class="flex gap-1 items-center text-foreground/75">
                <Icon icon="icon-park-outline:dashboard-one" :width="14" :height="14" aria-hidden="true" />
                <span class="text-xs sm:text-sm">速率</span>
                <NodeBandwidthBadge :node="data" />
              </div>
              <span class="text-xs sm:text-sm tabular-nums wrap-anywhere flex flex-row flex-wrap items-center gap-1">
                <Icon icon="tabler:chevron-up" width="12" height="12" aria-hidden="true" />
                {{ formatBytesPerSecond(data?.net_out ?? 0) }}
                <span class="px-0.5" />
                <Icon icon="tabler:chevron-down" width="12" height="12" aria-hidden="true" />
                {{ formatBytesPerSecond(data?.net_in ?? 0) }}
              </span>
            </div>
          </div>
        </CardX>
      </div>

      <section aria-labelledby="detail-history-heading" class="space-y-4 px-4 pt-2">
        <div
          class="flex min-w-0 flex-col gap-3 rounded-xl border border-border/60 px-3.5 py-3 sm:flex-row sm:items-center sm:justify-between sm:px-4"
          :class="pickSurfaceClass('bg-background/70', 'bg-background/50 backdrop-blur-xl')"
        >
          <h2 id="detail-history-heading" class="text-sm font-semibold text-foreground">
            历史监控
          </h2>
          <Tabs
            :model-value="String(historyHours)"
            class="min-w-0 max-w-full sm:shrink-0"
            @update:model-value="selectedHours = Number($event)"
          >
            <div class="flex min-w-0 overflow-x-auto px-0.5 py-0.5">
              <TabsList
                aria-label="历史图表时间范围"
                class="mx-auto sm:mx-0"
                :class="[
                  pickSurfaceClass(DETAIL_RANGE_TABS_LIST_PLAIN, DETAIL_RANGE_TABS_LIST_BLUR),
                  'before:bg-muted/80 before:ring-1 before:ring-border/60 sm:bg-muted/80 sm:ring-1 sm:ring-border/60',
                ]"
              >
                <TabsTrigger
                  v-for="hours in DETAIL_HISTORY_HOURS" :key="hours" :value="String(hours)"
                  :class="[DETAIL_RANGE_TAB_TRIGGER, 'cursor-pointer touch-manipulation']"
                >
                  <span data-testid="history-tab-pill" :class="DETAIL_RANGE_TAB_PILL">{{ hours < 24 ? `${hours}h` : `${hours / 24}d` }}</span>
                </TabsTrigger>
              </TabsList>
            </div>
          </Tabs>
        </div>

        <LoadChart :uuid="data.uuid" :hours="historyHours" />
        <div class="space-y-4">
          <ProbeHistory :uuid="data.uuid" :selected-hours="historyHours" detail-interactions />
          <PeerLatencyPanel :node-id="data.uuid" :hours="historyHours" />
        </div>
      </section>
    </template>
  </div>
</template>
