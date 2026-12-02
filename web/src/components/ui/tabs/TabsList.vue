<script setup lang="ts">
import type { TabsListProps } from 'reka-ui'
import type { HTMLAttributes } from 'vue'
import { TabsList } from 'reka-ui'
import { cn } from '@/lib/utils'
import { reactiveOmit } from '@/utils/vueHelpers'

const props = defineProps<TabsListProps & {
  class?: HTMLAttributes['class']
}>()

const delegatedProps = reactiveOmit(props, 'class')
</script>

<template>
  <TabsList
    data-slot="tabs-list"
    v-bind="delegatedProps"
    :class="cn('rounded-lg bg-muted p-[3px] group-data-horizontal/tabs:h-9 group-data-vertical/tabs:rounded-lg group/tabs-list inline-flex w-fit items-center justify-center text-muted-foreground group-data-vertical/tabs:h-fit group-data-vertical/tabs:flex-col', props.class)"
  >
    <slot />
  </TabsList>
</template>
