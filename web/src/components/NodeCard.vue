<script setup lang="ts">
import type { NodeData } from '@/stores/nodes'
import { Icon } from '@iconify/vue'
import { computed } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import NodeBandwidthBadge from '@/components/NodeBandwidthBadge.vue'
import NodeIpScores from '@/components/NodeIpScores.vue'
import NodeNetworkControls from '@/components/NodeNetworkControls.vue'
import NodeProbePanel from '@/components/NodeProbePanel.vue'
import NodeReturnRoutes from '@/components/NodeReturnRoutes.vue'
import NodeTagBadge from '@/components/NodeTagBadge.vue'
import { CardX } from '@/components/ui/card-x'
import { DataTooltip } from '@/components/ui/data-tooltip'
import { ProgressThin } from '@/components/ui/progress-thin'
import { useBackgroundSurface } from '@/composables/useBackgroundSurface'
import { useNodeFormatters } from '@/composables/useNodeFormatters'
import { useAppStore } from '@/stores/app'
import { formatDateTime, formatTrafficQuota, getStatus } from '@/utils/helper'
import { getNodeDisplayTags } from '@/utils/nodeBadges'
import { getDiskPercentage, getMemPercentage, getPriceTags, getRemainingTimeTagClass, hasRegion, trafficSelectionDetails, trafficSelectionMessage, trafficSourceLabel } from '@/utils/nodeHelpers'
import { getOSImage, getOSName } from '@/utils/osImageHelper'
import { getFlagSrc, getRegionDisplayName } from '@/utils/regionHelper'

const props = defineProps<{ node: NodeData }>()

const INTERACTIVE_SELECTOR = 'a, button, input, select, textarea, [role="button"], [role="link"]'
const router = useRouter()
const detailRoute = computed(() => ({
  name: 'instance-detail',
  params: { id: props.node.uuid },
}))

function handleCardClick(event: MouseEvent) {
  if (event.defaultPrevented || window.getSelection()?.toString())
    return
  const target = event.target as HTMLElement | null
  if (target?.closest(INTERACTIVE_SELECTOR))
    return
  void router.push(detailRoute.value)
}

const { pickSurfaceClass } = useBackgroundSurface()
const { formatBytes, formatBytesPerSecond, formatUptime } = useNodeFormatters()

const offlineTime = computed(() => formatDateTime(props.node.time))
const appStore = useAppStore()
const priceTags = computed(() => getPriceTags(props.node, appStore.lang))
const expiredDate = computed(() => props.node.expired_at && Number.isFinite(Date.parse(props.node.expired_at))
  ? formatDateTime(props.node.expired_at, 'YYYY-MM-DD')
  : '')

const cpuStatus = computed(() => getStatus(props.node.cpu ?? 0))
const memPercentage = computed(() => getMemPercentage(props.node))
const memStatus = computed(() => getStatus(memPercentage.value))
const diskPercentage = computed(() => getDiskPercentage(props.node))
const diskStatus = computed(() => getStatus(diskPercentage.value))

const selectedTraffic = computed(() => props.node.selected_traffic)
const localTrafficModes: Record<NodeData['traffic_limit_type'], string> = {
  sum: '本地计数：双向（上传 + 下载）',
  up: '本地计数：单向出站（仅上传）',
  down: '本地计数：单向入站（仅下载）',
  max: '本地计数：上传、下载中较大值',
  min: '本地计数：上传、下载中较小值',
}
const trafficMode = computed(() => {
  if (!selectedTraffic.value)
    return '流量计数方式未知'
  if (selectedTraffic.value.source === 'provider')
    return '服务商计费方向未知'
  return localTrafficModes[props.node.traffic_limit_type] ?? '本地计数方式未知'
})
const selectedQuota = computed(() => {
  const selection = selectedTraffic.value
  if (selection?.status === 'unlimited')
    return '∞'
  return selection?.limit_bytes
    ? formatTrafficQuota(selection.limit_bytes)
    : '额度未知'
})
const providerTraffic = computed(() => {
  const selection = selectedTraffic.value
  const external = props.node.external_traffic
  const staleAfter = 90 * 60 * 1000
  if (selection?.source === 'provider') {
    if (selection.status === 'unconfigured' || selection.status === 'disabled')
      return null

    return {
      name: selection.provider_name || external?.name || '服务商',
      used: selection.used_bytes,
      quota: selectedQuota.value,
      percentage: selection.percentage,
      stale: selection.used_bytes == null
        || (selection.status !== 'ready' && selection.status !== 'unlimited' && selection.status !== 'quota_missing')
        || (selection.last_success_unix_ms != null && Date.now() - selection.last_success_unix_ms > staleAfter),
    }
  }

  if (!external)
    return null
  const snapshot = external.snapshot
  return {
    name: external.name,
    used: snapshot?.used_bytes,
    quota: snapshot?.limit_bytes == null
      ? '未提供额度'
      : formatTrafficQuota(snapshot.limit_bytes),
    percentage: snapshot?.limit_bytes
      ? snapshot.used_bytes / snapshot.limit_bytes * 100
      : null,
    stale: !snapshot || external.status !== 'ok' || Date.now() - external.last_success_unix_ms > staleAfter,
  }
})
const customTags = computed(() => getNodeDisplayTags(props.node.tags))
</script>

<template>
  <CardX
    hoverable
    data-testid="node-card"
    class="node-card h-full w-full cursor-pointer border-none shadow-[0_0_0_1px] shadow-transparent transition-all duration-200 rounded-md bg-background/60 hover:bg-background hover:shadow-emerald-600/10 hover:shadow-[0_0_20px,0_0_0_1px] hover:-translate-y-0.5 hover:z-1"
    :class="[pickSurfaceClass('', 'backdrop-blur-sm'), !props.node.online && 'shadow-[0_0_0_1px] !shadow-red-600/20']"
    @click="handleCardClick"
  >
    <template #header>
      <div class="flex gap-2 min-w-0 items-center">
        <div class="size-2 shrink-0 rounded-full relative" :class="[props.node.online ? 'bg-emerald-600' : 'bg-red-600']">
          <div
            class="animate-ping absolute inset-0 rounded-full opacity-50"
            :class="[props.node.online ? 'bg-emerald-600' : 'bg-red-600']"
          />
        </div>
        <RouterLink
          :to="detailRoute"
          :aria-label="`查看 ${props.node.name} 节点详情`"
          :title="props.node.public_remark ? `${props.node.name}\n${props.node.public_remark}` : props.node.name"
          class="node-card-link text-md font-bold flex-1 min-w-0 truncate rounded-sm text-foreground no-underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          {{ props.node.name }}
        </RouterLink>
      </div>
    </template>

    <template #header-extra>
      <div class="flex gap-1.5 items-center">
        <div class="relative z-10 flex items-center">
          <NodeIpScores :node="node" />
        </div>
        <img :src="getOSImage(props.node.os)" :alt="getOSName(props.node.os)" class="size-4">
        <img
          v-if="hasRegion(props.node.region)" :src="getFlagSrc(props.node.region)"
          :alt="getRegionDisplayName(props.node.region)" class="size-5 shrink-0"
        >
      </div>
    </template>

    <template #default>
      <div class="flex flex-col gap-3">
        <div class="gap-x-3 gap-y-1 grid grid-cols-2">
          <!-- CPU -->
          <div class="flex flex-col gap-1">
            <div class="w-full text-xs flex flex-row justify-between">
              <span class="text-muted-foreground">
                CPU
              </span>
              <span>{{ (props.node.cpu ?? 0).toFixed(1) }}%</span>
            </div>
            <ProgressThin :percentage="props.node.cpu ?? 0" :status="cpuStatus" :height="4" />
            <div class="text-[11px] text-muted-foreground truncate">
              {{ props.node.load.toFixed(2) ?? 0 }}, {{ props.node.load5.toFixed(2) ?? 0 }}, {{
                props.node.load15.toFixed(2) ?? 0 }}
            </div>
          </div>

          <!-- 内存 -->
          <div class="flex flex-col gap-1">
            <div class="w-full text-xs flex flex-row justify-between">
              <span class="text-muted-foreground">
                内存
              </span>
              <span>{{ memPercentage.toFixed(1) }}%</span>
            </div>
            <ProgressThin :percentage="memPercentage" :status="memStatus" :height="4" />
            <DataTooltip :stop-click-propagation="false" placement="top" class="relative z-10 block" :disabled="!props.node.swap">
              <div data-testid="memory-usage" class="text-[11px] text-muted-foreground truncate">
                {{ formatBytes(props.node.ram ?? 0) }} / {{ formatBytes(props.node.mem_total ?? 0) }}
              </div>
              <template #content>
                <div class="flex items-center justify-between gap-3 whitespace-nowrap">
                  <span class="text-background/70">Swap</span>
                  <span>{{ formatBytes(props.node.swap ?? 0) }}</span>
                </div>
              </template>
            </DataTooltip>
          </div>

          <!-- 硬盘 -->
          <div class="flex flex-col gap-1">
            <div class="w-full text-xs flex flex-row justify-between">
              <span class="text-muted-foreground">
                硬盘
              </span>
              <span>{{ diskPercentage.toFixed(1) }}%</span>
            </div>
            <ProgressThin :percentage="diskPercentage" :status="diskStatus" :height="4" />
            <div data-testid="disk-usage" class="text-[11px] text-muted-foreground truncate">
              {{ formatBytes(props.node.disk ?? 0) }} / {{ formatBytes(props.node.disk_total ?? 0) }}
            </div>
          </div>

          <!-- 所选来源的流量进度；未知用量绝不展示成 0%。 -->
          <div class="flex flex-col gap-1">
            <div class="w-full text-xs flex flex-row justify-between">
              <span class="text-muted-foreground">流量</span>
              <span>{{ selectedTraffic?.percentage === null || selectedTraffic?.percentage === undefined ? '--' : `${selectedTraffic.percentage.toFixed(1)}%` }}</span>
            </div>
            <ProgressThin
              v-if="selectedTraffic?.percentage !== null && selectedTraffic?.percentage !== undefined"
              data-testid="traffic-progress" :percentage="Math.min(selectedTraffic.percentage, 100)" status="success" :height="4"
            />
            <div v-else role="img" class="h-1 rounded bg-muted" aria-label="流量额度使用率不可判定" />
            <DataTooltip
              :stop-click-propagation="false" placement="top" class="relative z-10 block rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" tabindex="0" role="group"
              persist-description
              :aria-label="`${trafficSourceLabel(selectedTraffic)}，${trafficMode}，上传 ${selectedTraffic?.up_bytes == null ? '暂无数据' : formatBytes(selectedTraffic.up_bytes)}，下载 ${selectedTraffic?.down_bytes == null ? '暂无数据' : formatBytes(selectedTraffic.down_bytes)}`"
            >
              <div class="text-[11px] text-muted-foreground truncate">
                {{ selectedTraffic?.used_bytes === null || selectedTraffic?.used_bytes === undefined ? '暂无用量' : formatBytes(selectedTraffic.used_bytes) }} /
                {{ selectedQuota }}
              </div>
              <template #content>
                <div class="flex items-center justify-between gap-3 whitespace-nowrap">
                  <div class="text-[11px] flex flex-col">
                    <div class="flex flex-row items-center gap-1">
                      <Icon icon="tabler:chevron-up" width="12" height="12" aria-hidden="true" />
                      {{ selectedTraffic?.up_bytes == null ? '--' : formatBytes(selectedTraffic.up_bytes) }}
                    </div>
                    <div class="flex flex-row items-center gap-1">
                      <Icon icon="tabler:chevron-down" width="12" height="12" aria-hidden="true" />
                      {{ selectedTraffic?.down_bytes == null ? '--' : formatBytes(selectedTraffic.down_bytes) }}
                    </div>
                  </div>
                </div>
              </template>
            </DataTooltip>
            <p v-if="trafficSelectionMessage(selectedTraffic)" role="status" class="text-[11px] text-muted-foreground truncate" :title="trafficSelectionDetails(selectedTraffic)">
              {{ trafficSelectionMessage(selectedTraffic) }}
            </p>
          </div>
        </div>
        <div v-if="providerTraffic" role="group" class="border-t border-border/60 pt-2 text-xs" aria-label="服务商记录流量">
          <div class="flex items-center justify-between gap-2">
            <span class="min-w-0 truncate text-muted-foreground" :title="providerTraffic.name">服务商流量 · {{ providerTraffic.name }}</span>
            <span v-if="providerTraffic.stale" class="shrink-0 font-medium text-foreground">{{ providerTraffic.used == null ? '待同步' : '上次值' }}</span>
          </div>
          <template v-if="providerTraffic.used != null">
            <div class="mt-1 flex items-center justify-between gap-2">
              <span class="text-muted-foreground">计费已用</span>
              <span data-testid="provider-usage" class="font-medium">{{ formatBytes(providerTraffic.used) }} / {{ providerTraffic.quota }}</span>
            </div>
            <ProgressThin
              v-if="providerTraffic.percentage != null"
              data-testid="traffic-progress" class="mt-1" :percentage="Math.min(providerTraffic.percentage, 100)"
              :status="providerTraffic.stale ? 'warning' : 'success'" :height="4"
            />
          </template>
          <p v-else class="mt-1 text-muted-foreground">
            暂无服务商流量快照
          </p>
        </div>
        <div class="relative text-[11px] text-muted-foreground">
          <div
            v-if="!props.node.online"
            class="pointer-events-none absolute inset-0 z-10 flex flex-col items-center justify-center space-y-1"
          >
            <span class="text-sm text-red-600">离线</span>
            <div>{{ offlineTime }}</div>
          </div>
          <div class="flex flex-col gap-y-2" :class="[!props.node.online && 'blur-xs opacity-60 pointer-events-none']">
            <div class="metric-row flex items-center">
              <span class="inline-flex shrink-0 items-center gap-1">
                速率
                <NodeBandwidthBadge :node="node" />
              </span>
              <div class="border-t-2 border-dotted border-gray-500/10 mx-2 flex-1" />
              <div class="truncate flex flex-row gap-1">
                <div class="text-green-600 flex flex-row items-center gap-1">
                  <Icon icon="tabler:chevron-up" width="12" height="12" />
                  {{ formatBytesPerSecond(props.node.net_out ?? 0) }}
                </div>
                <div class="text-blue-600 flex flex-row items-center gap-1">
                  <Icon icon="tabler:chevron-down" width="12" height="12" />
                  {{ formatBytesPerSecond(props.node.net_in ?? 0) }}
                </div>
              </div>
            </div>
            <div class="metric-row online-row flex items-center justify-between">
              <span class="truncate">
                在线
              </span>
              <div class="relative z-10 flex items-center">
                <NodeNetworkControls :node="node" compact />
              </div>
              <div class="border-t-2 border-dotted border-gray-500/10 mx-2 flex-1" />
              <span class="truncate">
                {{ props.node.uptime > 0 ? formatUptime(props.node.uptime) : '' }}
              </span>
            </div>
            <div class="metric-row flex items-center justify-between">
              <span class="truncate">费用</span>
              <div class="border-t-2 border-dotted border-gray-500/10 mx-2 flex-1" />
              <DataTooltip :stop-click-propagation="false" placement="left" class="relative z-10" :content="expiredDate" content-class="whitespace-nowrap">
                <span class="flex flex-row gap-1 truncate">
                  <template v-for="(tag, index) in priceTags" :key="index">
                    <span v-if="index > 0">·</span>
                    <span v-if="tag.value !== undefined"><span>{{ tag.prefix }}</span><span :class="getRemainingTimeTagClass(props.node)">{{ tag.value }}</span><span>{{ tag.suffix }}</span></span>
                    <span v-else :class="tag.highlight ? getRemainingTimeTagClass(props.node) : ''">{{ tag.text }}</span>
                  </template>
                </span>
              </DataTooltip>
            </div>
            <div class="route-line z-10">
              <NodeReturnRoutes :node="node" />
            </div>
            <NodeProbePanel :node="props.node" class="relative z-10" />
          </div>
        </div>
        <div v-if="customTags.length > 0" class="relative z-10 flex shrink-0 flex-wrap gap-1.5 items-center">
          <NodeTagBadge v-for="(tag, index) in customTags" :key="index" :text="tag.text" :color="tag.color" />
        </div>
      </div>
    </template>
  </CardX>
</template>

<style scoped>
.node-card {
  position: relative;
  overflow: hidden;
}

.node-card-link::after {
  content: '';
  position: absolute;
  inset: 0;
  z-index: 1;
}

.node-card :deep(.ip-quality-trigger) {
  background: transparent;
  border: 0;
  padding-inline: 2px;
  gap: 4px;
  box-shadow: none;
}
.node-card :deep(.ip-quality-trigger) {
  color: var(--muted-foreground);
}
.node-card :deep(.ip-quality-trigger:is([data-rating='纯净'], [data-rating='极度纯净'])) {
  color: var(--success);
}
.node-card :deep(.ip-quality-trigger:is([data-rating='良好'], [data-rating='中性'])) {
  color: var(--warning);
}
.node-card :deep(.ip-quality-trigger[data-rating='可疑']) {
  color: var(--destructive);
}
.node-card :deep(.score-prefix) {
  color: var(--muted-foreground);
  font-weight: 500;
}
.route-line {
  position: relative;
  display: flex;
  align-items: center;
}
.route-line > :deep(button) {
  flex: 1;
  min-width: 0;
}
.metric-row {
  height: 20px;
  line-height: 16px;
}
.metric-row :deep([aria-label^='标称带宽']) {
  min-height: 0;
  height: 15px;
  line-height: 15px;
  padding: 0 5px;
  border: 0;
  border-radius: 4px;
  box-shadow: none;
  background: var(--muted);
  font-size: 10px;
  font-weight: 550;
  font-variant-numeric: tabular-nums;
}
.online-row {
  position: relative;
}
</style>
