<script setup lang="ts">
import type { HTMLAttributes } from 'vue'
import { cn } from '@/lib/utils'

interface Props {
  show?: boolean
  description?: string
  contentClass?: HTMLAttributes['class']
  class?: HTMLAttributes['class']
}

const props = withDefaults(defineProps<Props>(), {
  show: true,
})
</script>

<template>
  <div :class="cn('relative', props.class)">
    <slot />
    <div
      v-if="show"
      :class="cn(
        'absolute inset-0 z-10 flex flex-col items-center justify-center gap-3 bg-card/60 backdrop-blur-sm',
        props.contentClass,
      )"
    >
      <span
        class="inline-block size-6 animate-spin rounded-full border-2 border-solid"
        style="border-color: color-mix(in srgb, currentColor 18%, transparent); border-top-color: currentColor;"
      />
      <span v-if="description" class="text-sm text-muted-foreground">
        {{ description }}
      </span>
    </div>
  </div>
</template>
