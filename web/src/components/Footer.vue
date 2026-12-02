<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import { DataTooltip } from '@/components/ui/data-tooltip'
import VisitorInfoCard from '@/components/VisitorInfoCard.vue'
import { useAppStore } from '@/stores/app'

const appStore = useAppStore()
const route = useRoute()

const formattedServerVersion = computed(() => appStore.publicSettings?.version ?? '')
const showVisitorInfo = computed(() => route.name === 'home' || route.name === 'instance-detail')
</script>

<template>
  <VisitorInfoCard v-if="showVisitorInfo" />
  <footer class="w-full sm:flex-row sm:gap-4 max-w-[1280px] mx-auto p-4">
    <div class="flex flex-row items-center justify-between text-xs text-muted-foreground">
      <div class="flex gap-1 items-center">
        Powered by
        <DataTooltip
          as="span"
          placement="top"
          :content="formattedServerVersion"
          :stop-click-propagation="false"
          describe-target="slot"
          persist-description
        >
          <template #default="{ describedBy }">
            <a
              href="https://github.com/petauron/senlun" target="_blank" rel="noopener noreferrer"
              :aria-describedby="describedBy"
              class="transition-opacity hover:opacity-80"
            >
              <span class="font-medium text-foreground">Senlun</span>
            </a>
          </template>
        </DataTooltip>
      </div>
    </div>
  </footer>
</template>
