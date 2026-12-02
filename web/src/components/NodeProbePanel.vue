<script setup lang="ts">
import type { NodeData } from '@/stores/nodes'
import { computed, defineAsyncComponent, ref } from 'vue'
import Background from '@/components/Background.vue'
import NodeProbeSummary from '@/components/NodeProbeSummary.vue'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { useNodeIpVersion } from '@/composables/useNodeIpVersion'
import { failureRateLabelForKinds } from '@/utils/probeLabels'

const props = defineProps<{ node: NodeData, compact?: boolean }>()

const open = ref(false)
const { version: probeIPVersion } = useNodeIpVersion(() => props.node)
const ProbeHistory = defineAsyncComponent(() => import('@/components/ProbeHistory.vue'))
const rateLabel = computed(() => failureRateLabelForKinds(props.node.probes?.map(probe => probe.kind) ?? []))
</script>

<template>
  <div>
    <div
      v-if="compact" role="button" tabindex="0" class="block w-full rounded-sm text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      @click.stop="open = true" @keydown.enter.self.stop.prevent="open = true" @keydown.space.self.stop.prevent="open = true"
    >
      <NodeProbeSummary :probes="node.probes" compact :ip-version="probeIPVersion" />
      <span class="sr-only">{{ node.name }} 延迟 / {{ rateLabel }}详情</span>
    </div>
    <NodeProbeSummary v-else :probes="node.probes" :ip-version="probeIPVersion" :node-name="node.name" @open="open = true" />
    <Dialog v-model:open="open">
      <DialogContent
        class="max-w-6xl gap-0 overflow-hidden border-emerald-600/10 bg-background p-0 shadow-[0_0_2rem] shadow-emerald-800/10 transition-all"
        @click.stop
      >
        <DialogHeader class="relative isolate flex h-13 flex-row items-center overflow-hidden px-4">
          <DialogTitle class="relative z-10 min-w-0 flex-1 truncate pr-8">
            {{ node.name }} 延迟 / {{ rateLabel }}
          </DialogTitle>
          <DialogDescription class="sr-only">
            TCP 界面的“丢包”表示连接探测失败率，并非 ICMP 数据包丢失；HTTP 显示请求失败率。详情按所选时间范围统计。
          </DialogDescription>
          <Background inline />
        </DialogHeader>
        <div class="max-h-[calc(90dvh-4rem)] overflow-y-auto p-4 pt-0">
          <ProbeHistory v-if="open" :uuid="node.uuid" />
        </div>
      </DialogContent>
    </Dialog>
  </div>
</template>
