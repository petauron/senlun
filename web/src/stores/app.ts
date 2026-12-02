import type { PublicSettings } from '@/utils/api'
import type { ByteDecimalsConfig } from '@/utils/helper'
import { usePreferredDark, useStorageAsync } from '@vueuse/core'
import { defineStore } from 'pinia'
import { computed, ref, watch } from 'vue'

export type ThemeMode = 'auto' | 'light' | 'dark'
type NodeViewMode = 'card' | 'list'
type EarthViewMode = 'maps' | 'cards' | 'hide'

/** 固定的字节精度配置 */
const BYTE_DECIMALS: ByteDecimalsConfig = {
  B: 0,
  KB: 0,
  MB: 1,
  GB: 1,
  TB: 2,
}

function isValidThemeMode(value: unknown): value is ThemeMode {
  return value === 'auto' || value === 'light' || value === 'dark'
}

function isValidEarthViewMode(value: unknown): value is EarthViewMode {
  return value === 'maps' || value === 'cards' || value === 'hide'
}

function isValidViewMode(value: string | null): value is NodeViewMode {
  return value === 'card' || value === 'list'
}

const useAppStore = defineStore('app', () => {
  const loading = ref<boolean>(true)
  const themeMode = useStorageAsync<ThemeMode>('themeMode', 'auto', localStorage)
  const publicSettings = ref<PublicSettings>()
  const nodeSelectedGroup = useStorageAsync<string>('nodeSelectedGroup', 'all', localStorage)
  const isLoggedIn = ref<boolean>(false)
  const connectionError = ref<boolean>(false)
  const homeScrollPosition = ref<number>(0)
  const storedViewMode = useStorageAsync<NodeViewMode | null>('nodeViewMode', null, localStorage)

  // IPv4 is the default; retain at most 1,000 node-specific IPv6 selections.
  const storedIPv6ProbeNodes = useStorageAsync<string[]>('homeIPv6ProbeNodes', [], localStorage)

  function getHomeProbeIPVersion(nodeUuid: string): 'ipv4' | 'ipv6' {
    return Array.isArray(storedIPv6ProbeNodes.value) && storedIPv6ProbeNodes.value.slice(-1000).includes(nodeUuid)
      ? 'ipv6'
      : 'ipv4'
  }

  function setHomeProbeIPVersion(nodeUuid: string, version: 'ipv4' | 'ipv6') {
    const previous = Array.isArray(storedIPv6ProbeNodes.value)
      ? storedIPv6ProbeNodes.value.filter(id => typeof id === 'string' && id !== nodeUuid)
      : []
    storedIPv6ProbeNodes.value = (version === 'ipv6'
      ? [...previous, nodeUuid]
      : previous).slice(-1000)
  }

  const nodeViewMode = computed<NodeViewMode>({
    get: () => {
      if (storedViewMode.value !== null && isValidViewMode(storedViewMode.value)) {
        return storedViewMode.value
      }
      return 'card'
    },
    set: (val) => {
      storedViewMode.value = val
    },
  })

  const byteDecimals: ByteDecimalsConfig = { ...BYTE_DECIMALS }

  const earthViewMode = computed<EarthViewMode>(() => {
    const settings = publicSettings.value?.theme_settings
    if (settings && typeof settings.earthViewMode === 'string' && isValidEarthViewMode(settings.earthViewMode)) {
      return settings.earthViewMode
    }
    return 'maps'
  })

  watch(publicSettings, (settings) => {
    if (settings && !isValidViewMode(storedViewMode.value)) {
      storedViewMode.value = 'card'
    }
  }, { immediate: true })

  const prefersDark = usePreferredDark()

  watch(themeMode, (mode) => {
    if (!isValidThemeMode(mode)) {
      themeMode.value = 'auto'
    }
  }, { immediate: true })

  const isDark = computed(() => {
    if (themeMode.value === 'auto') {
      return prefersDark.value
    }
    return themeMode.value === 'dark'
  })

  const resolvedThemeMode = computed<'light' | 'dark'>(() => isDark.value ? 'dark' : 'light')

  function updateThemeMode(mode?: ThemeMode) {
    if (mode) {
      themeMode.value = isValidThemeMode(mode)
        ? mode
        : 'auto'
      return
    }

    const nextMode: Record<ThemeMode, ThemeMode> = {
      auto: 'light',
      light: 'dark',
      dark: 'auto',
    }

    const currentMode = isValidThemeMode(themeMode.value)
      ? themeMode.value
      : 'auto'
    themeMode.value = nextMode[currentMode]
  }

  function updateLoginState(loggedIn: boolean) {
    isLoggedIn.value = loggedIn
  }

  return {
    loading,
    themeMode,
    isDark,
    resolvedThemeMode,
    nodeSelectedGroup,
    nodeViewMode,
    getHomeProbeIPVersion,
    setHomeProbeIPVersion,
    byteDecimals,
    earthViewMode,
    publicSettings,
    isLoggedIn,
    connectionError,
    homeScrollPosition,
    updateThemeMode,
    updateLoginState,
  }
})

export { useAppStore }
