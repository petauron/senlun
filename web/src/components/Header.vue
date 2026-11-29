<script setup lang="ts">
import { Icon } from '@iconify/vue'
import { computed, inject, provide, ref } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { Avatar, AvatarFallback, AvatarImage } from '@/components/ui/avatar'
import { Button } from '@/components/ui/button'
import { DataTooltip, dataTooltipGroupKey } from '@/components/ui/data-tooltip'
import { useAppStore } from '@/stores/app'

const route = useRoute()
const router = useRouter()
const appStore = useAppStore()

const isScrolled = inject<ReturnType<typeof ref<boolean>>>('isScrolled', ref(false))

provide(dataTooltipGroupKey, ref<string | null>(null))

const siteFavicon = '/senlun-avatar.png'

const actionButtons = computed(() => {
  const buttons = [
    {
      title: '网络质量',
      icon: 'tabler:gauge',
      action: 'networkQuality',
    },
    {
      title: appStore.themeMode === 'auto'
        ? '自动主题'
        : appStore.themeMode === 'light'
          ? '浅色主题'
          : '深色主题',
      icon: appStore.themeMode === 'auto'
        ? 'icon-park-outline:dark-mode'
        : appStore.themeMode === 'light'
          ? 'icon-park-outline:sun-one'
          : 'icon-park-outline:moon',
      action: 'toggleTheme',
    },
  ]

  if (appStore.isLoggedIn || !appStore.hideAdminEntryWhenLoggedOut) {
    buttons.push({
      title: '后台管理',
      icon: 'icon-park-outline:setting',
      action: 'jumpToSetting',
    })
  }
  return buttons
})

function handleButtonClick(action: string) {
  switch (action) {
    case 'networkQuality':
      void router.push('/network-quality')
      break
    case 'toggleTheme':
      appStore.updateThemeMode()
      break
    case 'jumpToSetting':
      void router.push('/admin')
      break
  }
}

const sitename = computed(() => appStore.publicSettings?.sitename || 'Senlun')
</script>

<template>
  <header
    class="transition-all duration-200 top-0 sticky z-10 border-b border-transparent"
    :class="[
      isScrolled ? 'backdrop-blur-xl' : 'bg-transparent',
      route.name === 'admin' && 'after:block after:h-6',
    ]"
  >
    <div class="px-4 flex-between h-14 max-w-[1280px] mx-auto">
      <RouterLink
        to="/"
        :aria-label="`返回 ${sitename} 首页`"
        class="flex items-center gap-3 rounded-sm text-foreground no-underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <Avatar class="size-8">
          <AvatarImage :src="siteFavicon" :alt="sitename" />
          <AvatarFallback>{{ sitename.slice(0, 1) }}</AvatarFallback>
        </Avatar>
        <span class="m-0 text-lg font-semibold">
          {{ sitename }}
        </span>
      </RouterLink>
      <div class="flex items-center gap-2">
        <DataTooltip
          v-for="button in actionButtons" :key="button.action" :content="button.title" placement="bottom"
          content-class="whitespace-nowrap text-[11px] px-2" describe-target="slot" persist-description
          align-bridge-to-trigger
        >
          <template #default="{ describedBy }">
            <Button
              variant="ghost" size="icon-sm" :aria-label="button.title"
              :aria-describedby="describedBy"
              @click="handleButtonClick(button.action)"
            >
              <Icon aria-hidden="true" :icon="button.icon" :width="18" :height="18" />
            </Button>
          </template>
        </DataTooltip>
      </div>
    </div>
  </header>
</template>
