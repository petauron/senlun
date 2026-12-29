<script setup lang="ts">
import type { NodeData } from '@/stores/nodes'
import type { Client, IpClassification } from '@/utils/rpc'
import { Icon } from '@iconify/vue'
import { computed, onUnmounted, ref, watch } from 'vue'
import NodeIpVersionSwitch from '@/components/NodeIpVersionSwitch.vue'
import { Button } from '@/components/ui/button'
import { useNodeIpVersion } from '@/composables/useNodeIpVersion'
import { useAuthStore } from '@/stores/auth'
import { useNodesStore } from '@/stores/nodes'
import { getSharedApi } from '@/utils/api'
import { normalizeIpClassification } from '@/utils/nodeBadges'
import { applyRefreshedIpScore, isIpScoreLookupEnabled } from '@/utils/nodeHelpers'

const props = withDefaults(defineProps<{ node: NodeData, compact?: boolean, mobileTouchTarget?: boolean }>(), {
  compact: false,
  mobileTouchTarget: false,
})
const auth = useAuthStore()
const nodes = useNodesStore()
const { family, version, versions } = useNodeIpVersion(() => props.node)
const submitting = ref(false)
const message = ref('')
const active = computed(() => props.node.return_route_checks?.find(value => value.state === 'pending' || value.state === 'running'))
const current = computed(() => props.node.return_route_checks?.find(value => value.family === family.value))
const report = computed(() => props.node.return_routes?.find(value => value.family === family.value))
const address = computed(() => family.value === 4
  ? props.node.ipv4
  : props.node.ipv6)
const busy = computed(() => submitting.value || !!active.value)
const ready = computed(() => props.node.online && !!address.value && props.node.return_route_capability === 'ready')
const hint = computed(() => {
  if (!props.node.online)
    return '节点离线，暂时无法检测'
  if (!address.value)
    return '当前网络版本尚未配置地址'
  if (props.node.return_route_capability === 'pending' || props.node.return_route_capability === undefined)
    return '等待探针上报能力'
  if (props.node.return_route_capability === 'unavailable')
    return '该节点暂不具备回程检测条件'
  return isIpScoreLookupEnabled(props.node)
    ? '检测当前网络版本的上海三网回程，并更新 IP 评分'
    : '检测当前网络版本的上海三网回程'
})
const status = computed(() => {
  if (active.value && active.value.family !== family.value)
    return `V${active.value.family} 检测中`
  if (current.value?.state === 'pending')
    return '排队中'
  if (current.value?.state === 'running')
    return '检测中'
  if (current.value?.state === 'failed') {
    return report.value
      ? '检测失败 · 显示上次结果'
      : '检测未完成'
  }
  if (report.value?.address_changed)
    return '地址已变更 · 需重新检测'
  if (report.value) {
    return `更新于 ${new Date(report.value.checked_at_unix_ms).toLocaleString([], {
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
    })}`
  }
  return '尚未检测'
})

type NetworkState = Pick<Client, 'return_routes' | 'return_route_checks' | 'return_route_capability'>
function apply(uuid: string, result: NetworkState) {
  const node = nodes.nodes.find(value => value.uuid === uuid)
  if (node) {
    node.return_routes = result.return_routes
    node.return_route_checks = result.return_route_checks
    node.return_route_capability = result.return_route_capability
  }
}

let timer: ReturnType<typeof setTimeout> | undefined
let disposed = false
function schedule() {
  clearTimeout(timer)
  if (disposed || !auth.loggedIn || !active.value)
    return
  if (Date.now() - active.value.created_at_unix_ms > 20 * 60_000) {
    message.value = '状态刷新已暂停，请重新打开详情查看。'
    return
  }
  // Poll only an explicit live job. No page-load probe or background fleet scan.
  timer = setTimeout(async () => {
    const uuid = props.node.uuid
    try {
      const result = await getSharedApi().get<NetworkState>(`admin/nodes/${encodeURIComponent(uuid)}/return-routes`)
      if (!disposed && props.node.uuid === uuid)
        apply(uuid, result)
      if (message.value === '检测状态暂时无法刷新，已有结果保留。')
        message.value = ''
    }
    catch {
      if (!disposed)
        message.value = '检测状态暂时无法刷新，已有结果保留。'
    }
    finally {
      schedule()
    }
  }, 3000)
}
watch([
  () => props.node.uuid,
  () => active.value?.state,
  () => auth.loggedIn,
], schedule, { immediate: true })
watch(family, () => {
  message.value = ''
})
onUnmounted(() => {
  disposed = true
  clearTimeout(timer)
})

async function detect() {
  if (busy.value || !ready.value)
    return
  const uuid = props.node.uuid
  const selectedFamily = family.value
  const ip = address.value
  submitting.value = true
  message.value = ''
  try {
    const result = await getSharedApi().post<NetworkState>(`admin/nodes/${encodeURIComponent(uuid)}/return-routes/check`, { family: selectedFamily })
    apply(uuid, result)
    const currentNode = nodes.nodes.find(value => value.uuid === uuid) ?? props.node
    if (ip && isIpScoreLookupEnabled(currentNode)) {
      try {
        const score = await getSharedApi().post<{
          data: {
            reputation: { trust_score: number | null }
            classification?: IpClassification | null
          }
          meta: { updated_at: string }
        }>('admin/ip-info/v1/refresh', { uuid, ip })
        const node = nodes.nodes.find(value => value.uuid === uuid)
        applyRefreshedIpScore(node, selectedFamily, ip, {
          family: selectedFamily,
          score: score.data.reputation.trust_score,
          provider: 'Net.Coffee',
          updated_at_unix_ms: Date.parse(score.meta.updated_at),
          classification: normalizeIpClassification(score.data.classification),
        })
      }
      catch {
        if (!disposed && family.value === selectedFamily)
          message.value = 'IP 评分暂未更新，回程状态见上方。'
      }
    }
  }
  catch {
    if (!disposed && props.node.uuid === uuid && family.value === selectedFamily)
      message.value = '暂未发起检测，请确认节点在线且探针已上报能力，或稍后重试。'
  }
  finally {
    submitting.value = false
    schedule()
  }
}
</script>

<template>
  <div v-if="compact" class="ml-1 inline-flex shrink-0 items-center gap-0.5">
    <button
      v-if="versions.length > 1" type="button" class="h-5 rounded bg-muted px-1 text-[10px] font-semibold hover:text-foreground focus-visible:outline-ring"
      :aria-label="`当前 IPv${family}，切换 IP 版本`"
      @keydown.enter.stop @keydown.space.stop
      @click.stop="version = family === 4 ? 'ipv6' : 'ipv4'"
    >
      V{{ family }} <span aria-hidden="true">⇄</span>
    </button>
    <button
      v-if="auth.loggedIn" type="button" class="flex size-5 items-center justify-center rounded hover:bg-accent disabled:opacity-50"
      :disabled="busy || !ready" :aria-busy="busy" :title="busy ? status : hint" :aria-label="`${node.name} 检测 IPv${family} 网络质量`"
      @keydown.enter.stop @keydown.space.stop
      @click.stop="detect"
    >
      <Icon icon="lucide:refresh-cw" class="size-3.5" :class="{ 'motion-safe:animate-spin': busy }" />
    </button>
    <span v-if="message || busy" role="status" class="absolute bottom-full left-0 z-10 rounded bg-popover px-2 py-1 text-xs">{{ message || status }}</span>
  </div>
  <div v-else class="space-y-1.5 py-1">
    <div
      class="flex min-h-8 justify-between gap-2"
      :class="mobileTouchTarget
        ? 'flex-col items-stretch sm:flex-row sm:items-center'
        : 'items-center'"
    >
      <div class="min-w-0 flex-1">
        <div class="text-[11px] font-medium text-foreground">
          网络质量
        </div>
        <div class="truncate text-[10px] text-muted-foreground" role="status">
          {{ status }}
        </div>
      </div>
      <div
        class="flex shrink-0 items-center"
        :class="mobileTouchTarget
          ? 'w-full justify-between gap-4 sm:w-auto sm:justify-end sm:gap-2.5'
          : 'gap-1'"
      >
        <NodeIpVersionSwitch :node="node" :mobile-touch-target="mobileTouchTarget" />
        <Button
          v-if="auth.loggedIn"
          variant="ghost"
          size="xs"
          class="rounded-full"
          :class="mobileTouchTarget
            ? 'group/detect ml-auto h-11 min-h-11 min-w-11 bg-transparent px-0 hover:bg-transparent dark:hover:bg-transparent active:not-aria-[haspopup]:translate-y-0 sm:ml-0 sm:h-7 sm:min-h-0 sm:min-w-0 sm:px-2 sm:text-[10px] sm:hover:bg-accent sm:hover:text-accent-foreground dark:sm:hover:bg-accent/50'
            : 'h-7 px-2 text-[10px]'"
          :disabled="busy || !ready"
          :title="hint"
          :aria-label="`${node.name} 检测 IPv${family} 网络质量`"
          @keydown.enter.stop @keydown.space.stop
          @click.stop="detect"
        >
          <span
            v-if="mobileTouchTarget"
            data-testid="network-detect-pill"
            class="inline-flex h-[26px] items-center justify-center whitespace-nowrap rounded-full bg-muted/60 px-2.5 text-[11px] font-medium max-sm:leading-none text-foreground/85 transition-colors motion-reduce:transition-none group-hover/detect:bg-muted group-hover/detect:text-foreground sm:h-auto sm:bg-transparent sm:px-0 sm:text-[10px] sm:font-normal sm:leading-4 sm:group-hover/detect:bg-transparent"
          >
            <Icon icon="lucide:refresh-cw" class="mr-1 size-3" :class="{ 'animate-spin motion-reduce:animate-none': busy }" aria-hidden="true" />
            {{ busy ? '检测中' : '检测' }}
          </span>
          <template v-else>
            <Icon icon="lucide:refresh-cw" class="mr-1 size-3" :class="{ 'animate-spin motion-reduce:animate-none': busy }" aria-hidden="true" />
            {{ busy ? '检测中' : '检测' }}
          </template>
        </Button>
      </div>
    </div>
    <p v-if="message && auth.loggedIn" role="status" class="text-[10px] leading-relaxed text-muted-foreground">
      {{ message }}
    </p>
  </div>
</template>
