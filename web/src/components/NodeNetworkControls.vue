<script setup lang="ts">
import type { NodeData } from '@/stores/nodes'
import NodeIpVersionSwitch from '@/components/NodeIpVersionSwitch.vue'
import { useNodeIpVersion } from '@/composables/useNodeIpVersion'

const props = withDefaults(defineProps<{ node: NodeData, compact?: boolean, mobileTouchTarget?: boolean }>(), {
  compact: false,
  mobileTouchTarget: false,
})
const { family, version, versions } = useNodeIpVersion(() => props.node)
</script>

<template>
  <div v-if="compact" class="ml-1 inline-flex shrink-0 items-center">
    <button
      v-if="versions.length > 1"
      type="button"
      class="h-5 rounded bg-muted px-1 text-[10px] font-semibold hover:text-foreground focus-visible:outline-ring"
      :aria-label="`当前 IPv${family}，切换 IP 版本`"
      @keydown.enter.stop @keydown.space.stop
      @click.stop="version = family === 4 ? 'ipv6' : 'ipv4'"
    >
      V{{ family }} <span aria-hidden="true">⇄</span>
    </button>
  </div>
  <div v-else-if="versions.length > 1" class="py-1">
    <div
      class="flex min-h-8 justify-between gap-2"
      :class="mobileTouchTarget
        ? 'flex-col items-stretch sm:flex-row sm:items-center'
        : 'items-center'"
    >
      <div class="min-w-0 flex-1">
        <div class="text-[11px] font-medium text-foreground">
          IP 版本
        </div>
        <div class="truncate text-[10px] text-muted-foreground">
          当前显示 IPv{{ family }} 评分、解锁与探测视图
        </div>
      </div>
      <div
        class="flex shrink-0 items-center"
        :class="mobileTouchTarget
          ? 'w-full justify-between gap-4 sm:w-auto sm:justify-end sm:gap-2.5'
          : 'gap-1'"
      >
        <NodeIpVersionSwitch :node="node" :mobile-touch-target="mobileTouchTarget" />
      </div>
    </div>
  </div>
</template>
