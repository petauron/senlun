<script setup lang="ts">
import type { DialogTitleProps } from 'reka-ui'
import type { HTMLAttributes } from 'vue'
import { DialogTitle } from 'reka-ui'
import { cn } from '@/lib/utils'
import { reactiveOmit } from '@/utils/vueHelpers'

const props = defineProps<DialogTitleProps & {
  class?: HTMLAttributes['class']
}>()

const delegatedProps = reactiveOmit(props, 'class')
</script>

<template>
  <DialogTitle
    v-bind="delegatedProps"
    :class="cn('text-base font-semibold leading-none tracking-normal text-foreground', props.class)"
  >
    <slot />
  </DialogTitle>
</template>
