<script setup lang="ts">
import type { NodeData } from '@/stores/nodes'
import type { Client, IpClassification } from '@/utils/rpc'
import { Icon } from '@iconify/vue'
import { computed, onUnmounted, ref, watch } from 'vue'
import NodeIpVersionSwitch from '@/components/NodeIpVersionSwitch.vue'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle, DialogTrigger } from '@/components/ui/dialog'
import { useNodeIpVersion } from '@/composables/useNodeIpVersion'
import { useAuthStore } from '@/stores/auth'
import { useNodesStore } from '@/stores/nodes'
import { ApiError, getSharedApi } from '@/utils/api'
import { getGoogleUnlockDisplay, getOrderedUnlockServices } from '@/utils/ipUnlock'
import { getIpClassificationDisplay, getIpScoreGrade, nodeBadgeClass, normalizeIpClassification } from '@/utils/nodeBadges'

const props = withDefaults(defineProps<{ node: NodeData, showChinaBadge?: boolean }>(), {
  showChinaBadge: true,
})
const auth = useAuthStore()
const open = ref(false)
const busy = ref(false)
const submittingUnlock = ref(false)
const message = ref('')
const nodesStore = useNodesStore()
const { family } = useNodeIpVersion(() => props.node)
const entry = computed(() => props.node.ip_scores?.find(value => value.family === family.value))
const address = computed(() => family.value === 4
  ? props.node.ipv4
  : props.node.ipv6)
const score = computed(() => {
  const value = entry.value?.score
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 && value <= 100
    ? value
    : null
})
const grade = computed(() => getIpScoreGrade(score.value))
const classificationInfo = computed(() => getIpClassificationDisplay(
  entry.value?.classification,
  Boolean(entry.value?.updated_at_unix_ms),
))
const displayScore = computed(() => score.value ?? '—')
const routeReport = computed(() => props.node.return_routes?.find(report => report.family === family.value))
const unlockReport = computed(() => props.node.ip_unlocks?.find(report => report.family === family.value))
const unlockActive = computed(() => props.node.ip_unlock_checks?.find(check => check.state === 'pending' || check.state === 'running'))
const unlockCurrent = computed(() => props.node.ip_unlock_checks?.find(check => check.family === family.value))
const unlockBusy = computed(() => submittingUnlock.value || !!unlockActive.value)
const unlockReady = computed(() => props.node.online && !!address.value && props.node.ip_unlock_capability === 'ready')
const scoreLookupEnabled = computed(() => Array.isArray(props.node.ip_scores))
const scoreRefreshReady = computed(() => scoreLookupEnabled.value && !!address.value)
const scoreRefreshHint = computed(() => {
  if (!scoreLookupEnabled.value)
    return 'IP 信息查询未启用，请先在「站点设置」中开启'
  if (!address.value)
    return '当前网络版本暂无可查询的地址'
  return '向 Net.Coffee 刷新当前 IP 评分与分类'
})
const googleInfo = computed(() => getGoogleUnlockDisplay(unlockReport.value))
const triggerAriaLabel = computed(() => {
  const parts = [`${props.node.name} IPv${family.value} IP 评分 ${displayScore.value} ${grade.value.label}`]
  if (classificationInfo.value.known)
    parts.push(classificationInfo.value.label)
  if (googleInfo.value.isChina)
    parts.push('Google 已送中')
  parts.push('查看详情')
  return parts.join('，')
})
const unlockServices = computed(() => getOrderedUnlockServices(unlockReport.value, family.value))
const visible = computed(() => Boolean(props.node.ip_scores?.length || props.node.ip_unlocks?.length || props.node.ipv4 || props.node.ipv6))

const unlockHint = computed(() => {
  if (!props.node.online)
    return '节点离线，暂时无法检测解锁'
  if (!address.value)
    return '当前网络版本暂无可查询的地址'
  if (props.node.ip_unlock_capability === 'pending' || props.node.ip_unlock_capability === undefined)
    return '等待探针上报能力，请稍后重试'
  if (props.node.ip_unlock_capability !== 'ready')
    return '该节点暂不具备解锁检测条件'
  return '通过节点 Agent 轻量探测流媒体解锁与 Google 送中状态'
})

const unlockStatusLabel = computed(() => {
  if (unlockActive.value && unlockActive.value.family !== family.value)
    return `V${unlockActive.value.family} 探测中`
  if (unlockCurrent.value?.state === 'pending')
    return '排队中'
  if (unlockCurrent.value?.state === 'running')
    return '探测中'
  if (unlockCurrent.value?.state === 'failed') {
    return unlockReport.value
      ? '上次探测失败'
      : '探测未完成'
  }
  return ''
})

type UnlockState = Pick<Client, 'ip_unlocks' | 'ip_unlock_checks' | 'ip_unlock_capability'>

function applyUnlock(uuid: string, result: UnlockState) {
  const current = nodesStore.nodes.find(node => node.uuid === uuid)
  if (current) {
    current.ip_unlocks = result.ip_unlocks
    current.ip_unlock_checks = result.ip_unlock_checks
    current.ip_unlock_capability = result.ip_unlock_capability
  }
}

let timer: ReturnType<typeof setTimeout> | undefined
let disposed = false

function scheduleUnlockPoll() {
  clearTimeout(timer)
  if (disposed || !auth.loggedIn || !unlockActive.value)
    return
  if (Date.now() - unlockActive.value.created_at_unix_ms > 5 * 60_000) {
    message.value = '解锁状态刷新已暂停，请重新打开查看。'
    return
  }
  const activeFamily = unlockActive.value.family
  timer = setTimeout(async () => {
    const uuid = props.node.uuid
    try {
      const result = await getSharedApi().get<UnlockState>(`admin/nodes/${encodeURIComponent(uuid)}/ip-unlock`)
      if (disposed || props.node.uuid !== uuid)
        return
      applyUnlock(uuid, result)
      const finished = result.ip_unlock_checks?.find(check => check.family === activeFamily)
      if (finished?.state === 'succeeded') {
        message.value = '解锁与 Google 定位状态已更新。'
      }
      else if (finished?.state === 'failed') {
        message.value = finished.error === 'address_mismatch'
          ? '节点实际出口地址与登记地址不一致，未写入结果。'
          : '解锁检测未完成，请稍后重试。'
      }
    }
    catch {
      if (!disposed && props.node.uuid === uuid)
        message.value = '解锁状态暂时无法刷新，已有结果保留。'
    }
    finally {
      scheduleUnlockPoll()
    }
  }, 3000)
}

watch([
  () => props.node.uuid,
  () => unlockActive.value?.state,
  () => auth.loggedIn,
], scheduleUnlockPoll, { immediate: true })

watch(family, () => {
  message.value = ''
})

onUnmounted(() => {
  disposed = true
  clearTimeout(timer)
})

async function refresh() {
  const selectedFamily = family.value
  const uuid = props.node.uuid
  const ip = address.value
  if (!auth.loggedIn || !scoreLookupEnabled.value || !ip || busy.value)
    return
  busy.value = true
  message.value = ''
  try {
    const result = await getSharedApi().post<{
      data: {
        reputation: { trust_score: number | null }
        classification?: IpClassification | null
      }
      meta: { cache: string, updated_at: string, stale: boolean, warning: string | null }
    }>('admin/ip-info/v1/refresh', { uuid, ip })
    const current = nodesStore.nodes.find(node => node.uuid === uuid)
    const currentAddress = selectedFamily === 4
      ? current?.ipv4
      : current?.ipv6
    if (!current || currentAddress !== ip)
      return
    const classification = normalizeIpClassification(result.data.classification)
    current.ip_scores = [
      ...(current.ip_scores ?? []).filter(old => old.family !== selectedFamily),
      {
        family: selectedFamily,
        score: result.data.reputation.trust_score,
        provider: 'Net.Coffee',
        updated_at_unix_ms: Date.parse(result.meta.updated_at),
        classification,
      },
    ]
    if (family.value !== selectedFamily)
      return
    message.value = result.meta.stale || result.meta.warning
      ? '暂未获取新结果，请稍后重试。'
      : result.data.reputation.trust_score === null
        ? classification && classification.type !== 'unknown'
          ? result.meta.cache === 'hit'
            ? '已复用保存的 IP 分类，暂时没有可用评分。'
            : '已更新 IP 分类，暂时没有可用评分。'
          : '暂时没有可用评分。'
        : result.meta.cache === 'hit'
          ? '已复用保存的评分，检测时间保持不变。'
          : '评分已更新。'
  }
  catch {
    if (family.value === selectedFamily)
      message.value = '评分暂时无法更新，请稍后重试。'
  }
  finally {
    busy.value = false
  }
}

async function detectUnlock() {
  const selectedFamily = family.value
  const uuid = props.node.uuid
  if (!auth.loggedIn || unlockBusy.value || !unlockReady.value)
    return
  submittingUnlock.value = true
  message.value = ''
  try {
    const result = await getSharedApi().post<UnlockState>(`admin/nodes/${encodeURIComponent(uuid)}/ip-unlock/check`, { family: selectedFamily })
    if (!disposed && props.node.uuid === uuid) {
      applyUnlock(uuid, result)
      message.value = '已发起轻量解锁探测，探针领取后返回结果（通常 15–30 秒）。'
    }
  }
  catch (error) {
    if (!disposed && props.node.uuid === uuid && family.value === selectedFamily) {
      if (error instanceof ApiError && error.statusCode === 429)
        message.value = '解锁检测请求过于频繁，请稍后重试。'
      else if (error instanceof ApiError && error.statusCode === 409 && error.message === 'unlock_check_busy')
        message.value = '解锁检测进行中，请等待完成后再试。'
      else
        message.value = '暂未发起解锁检测，请确认节点在线且探针已上报能力，或稍后重试。'
    }
  }
  finally {
    submittingUnlock.value = false
  }
}
</script>

<template>
  <Dialog v-if="visible" v-model:open="open">
    <DialogTrigger as-child>
      <button
        type="button"
        class="ip-quality-trigger relative transition-shadow hover:shadow-md focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 before:absolute before:inset-x-0 before:-inset-y-2"
        :data-rating="grade.label" :class="[nodeBadgeClass, grade.tone]" :aria-label="triggerAriaLabel"
        @click.stop @keydown.stop
      >
        <span class="font-bold tabular-nums"><span class="score-prefix">IP</span> {{ displayScore }}</span>
        <span class="font-medium">{{ grade.label }}</span>
        <span
          v-if="classificationInfo.known"
          class="ip-classification-flag rounded-full border px-1.5 py-0.5 text-[10px] font-semibold leading-none"
          :class="classificationInfo.tone"
        >{{ classificationInfo.shortLabel }}</span>
        <span
          v-if="showChinaBadge && googleInfo.isChina"
          class="ip-cn-flag rounded-full border border-red-500/35 bg-[#fce4ec] px-1.5 py-0.5 text-[10px] font-semibold leading-none text-[#c62828] dark:border-[#f85149]/35 dark:bg-[#2d1416] dark:text-[#f85149]"
        >送中</span>
      </button>
    </DialogTrigger>
    <DialogContent class="max-h-[85dvh] overflow-y-auto max-w-sm gap-4 rounded-2xl border-border/60 p-5" @click.stop>
      <DialogHeader class="text-left pr-7">
        <DialogTitle>IP 质量</DialogTitle>
        <DialogDescription>{{ node.name }} · IPv{{ family }}</DialogDescription>
      </DialogHeader>
      <div class="flex flex-wrap items-center justify-between gap-2 border-y border-border py-4">
        <div class="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-1.5">
          <div class="quality-reading flex items-baseline gap-2" :data-rating="grade.label">
            <strong class="text-4xl tabular-nums">{{ displayScore }}</strong>
            <span class="text-xs text-muted-foreground">/100</span>
            <span class="text-sm font-semibold">{{ grade.label }}</span>
          </div>
          <span
            v-if="classificationInfo.known"
            class="self-center rounded-full border px-2 py-0.5 text-[11px] font-semibold leading-none"
            :class="classificationInfo.tone"
            :title="classificationInfo.detail || classificationInfo.label"
          >
            {{ classificationInfo.label }}
          </span>
        </div>
        <NodeIpVersionSwitch :node="node" />
      </div>
      <div class="flex items-center justify-between gap-2 rounded-xl border px-3 py-2 text-xs" :class="googleInfo.tone">
        <div class="flex min-w-0 items-center gap-2">
          <span class="size-2 shrink-0 rounded-full" :class="googleInfo.dot" aria-hidden="true" />
          <div class="min-w-0">
            <div class="font-semibold">
              Google：{{ googleInfo.label }}
            </div>
            <div v-if="googleInfo.hint" class="truncate text-[11px]">
              {{ googleInfo.hint }}
            </div>
          </div>
        </div>
        <span v-if="unlockStatusLabel" class="shrink-0 text-[11px] font-medium opacity-90">
          {{ unlockStatusLabel }}
        </span>
      </div>
      <div class="space-y-2">
        <div class="flex items-center justify-between text-xs">
          <span class="font-medium text-foreground">流媒体与 AI 解锁</span>
          <span class="text-[11px] text-muted-foreground">Agent 轻量探测</span>
        </div>
        <div class="grid grid-cols-2 gap-1.5">
          <div
            v-for="item in unlockServices"
            :key="item.id"
            class="flex items-center justify-between gap-1.5 rounded-lg border border-border/60 bg-muted/35 px-2.5 py-1.5 text-xs"
            :title="item.title"
          >
            <span class="truncate font-medium text-foreground">{{ item.name }}</span>
            <span class="shrink-0 rounded-full border px-1.5 py-0.5 text-[10px] font-semibold leading-none" :class="item.tone">
              {{ item.label }}
            </span>
          </div>
        </div>
      </div>
      <dl class="quality-meta">
        <dt>IP 类型</dt>
        <dd>
          <span>{{ classificationInfo.label }}</span>
          <span v-if="classificationInfo.detail" class="ml-1 text-[11px] text-muted-foreground">({{ classificationInfo.detail }})</span>
        </dd>
        <dt>评分来源</dt><dd>Net.Coffee</dd>
        <dt>评分更新</dt><dd>{{ entry?.updated_at_unix_ms ? new Date(entry.updated_at_unix_ms).toLocaleString() : '尚未检测' }}</dd>
        <dt>解锁更新</dt><dd>{{ unlockReport?.checked_at_unix_ms ? new Date(unlockReport.checked_at_unix_ms).toLocaleString() : '尚未检测' }}</dd>
        <dt>回程更新</dt><dd>{{ routeReport?.checked_at_unix_ms ? new Date(routeReport.checked_at_unix_ms).toLocaleString() : '尚未检测' }}</dd>
      </dl>
      <p v-if="auth.loggedIn && !address" class="text-xs text-muted-foreground">
        当前网络版本暂无可查询的地址。
      </p>
      <p v-else-if="auth.loggedIn && !scoreLookupEnabled" class="text-xs text-muted-foreground">
        IP 信息查询未启用，请先在「站点设置」中开启后再更新评分。
      </p>
      <p v-if="auth.loggedIn && address && !unlockReady" class="text-xs text-muted-foreground">
        {{ unlockHint }}
      </p>
      <p v-if="message" role="status" class="text-xs text-muted-foreground">
        {{ message }}
      </p>
      <div v-if="auth.loggedIn" class="grid grid-cols-2 gap-2">
        <Button variant="secondary" class="w-full rounded-lg" :title="scoreRefreshHint" :disabled="busy || !scoreRefreshReady" @click="refresh">
          <Icon icon="lucide:refresh-cw" class="mr-1.5 size-4" :class="{ 'animate-spin motion-reduce:animate-none': busy }" aria-hidden="true" />
          {{ busy ? '更新中…' : '更新评分' }}
        </Button>
        <Button variant="secondary" class="w-full rounded-lg" :title="unlockHint" :aria-busy="unlockBusy" :disabled="unlockBusy || !unlockReady" @click="detectUnlock">
          <Icon
            :icon="unlockBusy ? 'lucide:refresh-cw' : 'tabler:world-www'"
            class="mr-1.5 size-4"
            :class="{ 'animate-spin motion-reduce:animate-none': unlockBusy }"
            aria-hidden="true"
          />
          {{ unlockBusy ? '探测中…' : '检测解锁' }}
        </Button>
      </div>
    </DialogContent>
  </Dialog>
</template>

<style scoped>
.quality-reading {
  color: var(--muted-foreground);
}
.quality-reading:is([data-rating='纯净'], [data-rating='极度纯净']) {
  color: var(--success);
}
.quality-reading:is([data-rating='良好'], [data-rating='中性']) {
  color: var(--warning);
}
.quality-reading[data-rating='可疑'] {
  color: var(--destructive);
}
.quality-meta {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr);
  gap: 10px;
  font-size: 12px;
}
.quality-meta dt {
  color: var(--muted-foreground);
}
.quality-meta dd {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
</style>
