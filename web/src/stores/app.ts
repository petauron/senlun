import type { EarthViewMode, PublicSettings } from '@/utils/api'
import { defineStore } from 'pinia'
import { computed, ref, watch } from 'vue'
import { useLocalStorage, usePreferredDark } from '@/utils/vueHelpers'

export type ThemeMode = 'auto' | 'light' | 'dark'
type NodeViewMode = 'card' | 'list'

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
  const themeMode = useLocalStorage<ThemeMode>('themeMode', 'auto')
  const publicSettings = ref<PublicSettings>()
  const nodeSelectedGroup = useLocalStorage<string>('nodeSelectedGroup', 'all')
  const connectionError = ref<boolean>(false)
  const homeScrollPosition = ref<number>(0)
  const storedViewMode = useLocalStorage<NodeViewMode | null>('nodeViewMode', null)

  // IPv4 is the default; retain at most 1,000 node-specific IPv6 selections.
  const storedIPv6ProbeNodes = useLocalStorage<string[]>('homeIPv6ProbeNodes', [])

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

  const earthViewMode = computed<EarthViewMode>(() => {
    const mode = publicSettings.value?.earth_view_mode
    return isValidEarthViewMode(mode)
      ? mode
      : 'maps'
  })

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

  return {
    loading,
    themeMode,
    isDark,
    nodeSelectedGroup,
    nodeViewMode,
    getHomeProbeIPVersion,
    setHomeProbeIPVersion,
    earthViewMode,
    publicSettings,
    connectionError,
    homeScrollPosition,
    updateThemeMode,
  }
})

export { useAppStore }
