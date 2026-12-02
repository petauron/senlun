<script setup lang="ts">
import type { RouteLocationNormalized } from 'vue-router'
import type { ThemeListing, ThemeManifest, ThemeSettingsBaseline } from '@/utils/adminThemes'
import type { PendingUncertainThemeDeleteLock } from '@/utils/adminUncertain'
import { Icon } from '@iconify/vue'
import { computed, inject, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { useAdminAction } from '@/composables/useAdminAction'
import { ADMIN_DRAFT_REGISTRY_KEY, useAdminDraftGuard } from '@/composables/useAdminDraftGuard'
import { useAuthStore } from '@/stores/auth'
import { createSerializedRefresh } from '@/utils/adminRefresh'
import {
  canDeleteTheme,
  formatThemeSettingsJson,
  isActiveTheme,
  isBuiltinTheme,
  isThemeSettingsDraftDirty,
  isUncertainThemeDeleteError,
  localizedThemeValue,
  parseThemeSettingsJson,
  sameJsonValue,
  themeDeleteBlockedReason,
  themeDisplayName,
  themeProtectionNote,
  themeSubtitle,
  verifyThemeDeleteResync,
} from '@/utils/adminThemes'
import {
  getThemeDeleteUncertainLock,
  isSameActiveSession,
  setThemeDeleteUncertainLock,
  themeDeleteUncertainLocks,
} from '@/utils/adminUncertain'
import { ApiError, getSharedApi } from '@/utils/api'
import { getSessionGeneration } from '@/utils/session'

interface PendingThemeRemoveTarget {
  short: string
  name: string
}

interface PendingUncertainThemeSettingsSave {
  theme: string
  submitted: Record<string, unknown>
  message: string
  resyncError: string
}

const SETTINGS_MISMATCH_MESSAGE = '同步期间活动主题发生变化，未覆盖当前设置；请点击“重新同步”核对后再保存。'

const auth = useAuthStore()
const draftRegistry = inject(ADMIN_DRAFT_REGISTRY_KEY, null)
const listing = ref<ThemeListing | null>(null)
const selectedFile = ref<File | null>(null)
const fileInputRef = ref<HTMLInputElement | null>(null)
const installExpanded = ref(false)
const trusted = ref(false)
const settingsDraft = ref('{}')
const savedSettingsBaseline = ref<ThemeSettingsBaseline | null>(null)
const settingsSyncMismatch = ref(false)
const settingsValidationError = ref('')
const pendingUncertainSettings = ref<PendingUncertainThemeSettingsSave | null>(null)
const loadError = ref('')
const refreshLoading = ref(false)
const removingTarget = ref<PendingThemeRemoveTarget | null>(null)
const deleteSuggestsResync = ref(false)
const pendingDeleteLocks = themeDeleteUncertainLocks
let disposed = false
watch(settingsDraft, () => {
  settingsValidationError.value = ''
})

const themeRefresher = createSerializedRefresh<void, void>(
  async (_options, isLatest) => {
    if (disposed)
      return
    const response = await getSharedApi().get<{ data: ThemeListing }>('admin/theme/list')
    if (disposed)
      return
    const publicSettings = await getSharedApi().getPublicSettings()
    if (!disposed && isLatest()) {
      listing.value = response.data
      const theme = response.data.active
      const builtin = isBuiltinTheme(theme)
      settingsSyncMismatch.value = publicSettings.theme !== theme || (!builtin && !publicSettings.theme_settings)
      if (!settingsSyncMismatch.value) {
        const previous = savedSettingsBaseline.value
        const next = builtin
          ? null
          : { theme, value: publicSettings.theme_settings ?? {} }
        const preserveDraft = previous?.theme === theme
          && isThemeSettingsDraftDirty(settingsDraft.value, previous)
          && isThemeSettingsDraftDirty(settingsDraft.value, next)
        if (!preserveDraft)
          settingsDraft.value = formatThemeSettingsJson(next?.value)
        savedSettingsBaseline.value = next
      }
      loadError.value = ''
    }
  },
  (nextLoading) => {
    if (!disposed)
      refreshLoading.value = nextLoading
  },
)

function refresh(): Promise<void> {
  return themeRefresher.refresh(undefined)
}

const themeAction = useAdminAction(refresh)
const settingsAction = useAdminAction(refresh)
const deleteAction = useAdminAction(refresh)

const {
  busy: themeBusy,
  error: themeError,
  success: themeSuccess,
  needsResync: themeNeedsResync,
} = themeAction
const {
  busy: settingsBusy,
  error: settingsError,
  resyncError: settingsResyncError,
  success: settingsSuccess,
  needsResync: settingsNeedsResync,
} = settingsAction
const {
  busy: deleteBusy,
  error: deleteError,
  resyncError: deleteResyncError,
  success: deleteSuccess,
  outcome: deleteOutcome,
  needsResync: deleteNeedsResync,
} = deleteAction

watch(
  [
    () => savedSettingsBaseline.value?.theme ?? '',
    settingsSyncMismatch,
  ],
  ([nextTheme, nextMismatch], [prevTheme, prevMismatch]) => {
    if (settingsBusy.value)
      return
    if (prevTheme && nextTheme !== prevTheme) {
      settingsAction.clearFeedback()
      return
    }
    if (prevMismatch && !nextMismatch && !pendingUncertainSettings.value && !settingsNeedsResync.value)
      settingsAction.clearFeedback()
  },
)

const mutationBusy = computed(() => themeBusy.value || settingsBusy.value || deleteBusy.value)
const busy = computed(() => mutationBusy.value || refreshLoading.value)
const activeThirdPartyTheme = computed(() => {
  const active = listing.value?.active
  return active && !isBuiltinTheme(active)
    ? active
    : null
})
const hasLoadedSettingsForActive = computed(() => activeThirdPartyTheme.value !== null
  && savedSettingsBaseline.value?.theme === activeThirdPartyTheme.value)
const canSaveSettings = computed(() => hasLoadedSettingsForActive.value && !settingsSyncMismatch.value)
const hasUnsavedSettings = computed(() => isThemeSettingsDraftDirty(settingsDraft.value, savedSettingsBaseline.value))

const activeDeleteLocks = computed(() => Object.values(pendingDeleteLocks.value))
const activeRemovingUncertain = computed(() => {
  const target = removingTarget.value
  if (!target)
    return null
  return getThemeDeleteUncertainLock(target.short)
})
const removingTargetBlockedReason = computed(() => {
  const target = removingTarget.value
  if (!target)
    return ''
  return themeDeleteBlockedReason(target.short, listing.value)
})
const showListDeleteRefreshAlert = computed(() => removingTarget.value === null && deleteOutcome.value === 'refresh_failed' && Boolean(deleteError.value))
const showDialogResync = computed(() => Boolean(activeRemovingUncertain.value) || deleteSuggestsResync.value)
const showSettingsResync = computed(() => settingsNeedsResync.value || Boolean(pendingUncertainSettings.value) || settingsSyncMismatch.value)
const showTopSettingsMismatchAlert = computed(() => settingsSyncMismatch.value && !activeThirdPartyTheme.value && !hasUnsavedSettings.value)

function formatPendingAlert(message: string, resyncFailure: string): string {
  return resyncFailure
    ? `${message}（重新同步失败：${resyncFailure}）`
    : message
}

const settingsAlert = computed(() => {
  const pending = pendingUncertainSettings.value
  if (pending)
    return formatPendingAlert(pending.message, pending.resyncError)
  if (settingsSyncMismatch.value)
    return formatPendingAlert(SETTINGS_MISMATCH_MESSAGE, settingsResyncError.value)
  return settingsError.value
})

function isStayingOnThemesSection(to: RouteLocationNormalized): boolean {
  return to.name === 'admin' && to.query.section === 'themes'
}

const draftGuard = useAdminDraftGuard({
  isLoggedIn: () => auth.loggedIn,
  isDirty: () => hasUnsavedSettings.value,
  isBusy: () => mutationBusy.value,
  isStayingInSameContext: isStayingOnThemesSection,
})

const {
  pending: draftGuardPending,
  isOpen: draftGuardOpen,
  cancel: cancelDraftGuard,
  confirm: confirmDraftGuard,
  restoreFocus: restoreDraftGuardFocus,
} = draftGuard

const draftGuardSwitchTarget = computed(() => {
  const action = draftGuardPending.value
  if (action?.kind === 'switch')
    return action.targetLabel
  return ''
})

const draftGuardConfirmLabel = computed(() => {
  const action = draftGuardPending.value
  if (action?.kind === 'switch')
    return '放弃修改并切换'
  return '放弃修改并离开'
})

async function reloadInitial(): Promise<void> {
  loadError.value = ''
  try {
    await refresh()
  }
  catch (cause) {
    if (!disposed && auth.loggedIn) {
      loadError.value = cause instanceof Error
        ? cause.message
        : String(cause)
    }
  }
}

const unregisterDraft = draftRegistry?.register({
  section: 'themes',
  isDirty: () => hasUnsavedSettings.value,
  isBusy: () => busy.value,
  requestRefresh: () => {
    if (busy.value)
      return true
    void reloadInitial()
    return true
  },
})

function unlockUncertainDelete(short: string): void {
  if (!getThemeDeleteUncertainLock(short))
    return
  const next = { ...pendingDeleteLocks.value }
  delete next[short]
  pendingDeleteLocks.value = next
  if (deleteOutcome.value === 'uncertain')
    deleteAction.clearFeedback()
}

function chooseFile(event: Event): void {
  selectedFile.value = (event.target as HTMLInputElement).files?.[0] ?? null
}

async function install(): Promise<void> {
  if (!selectedFile.value || !trusted.value || busy.value)
    return
  const file = selectedFile.value
  loadError.value = ''
  if (deleteOutcome.value === 'saved')
    deleteAction.clearFeedback()
  await themeAction.run(async () => {
    await getSharedApi().postThemeZip('admin/theme/install', file)
  }, {
    message: '主题已安装，可在上方列表中启用。',
    onCommitted: () => {
      selectedFile.value = null
      trusted.value = false
      if (fileInputRef.value)
        fileInputRef.value.value = ''
    },
  })
}

async function performActivate(short: string): Promise<void> {
  if (busy.value)
    return
  const sessionGen = getSessionGeneration()
  loadError.value = ''
  if (deleteOutcome.value === 'saved')
    deleteAction.clearFeedback()
  await themeAction.run(async () => {
    await getSharedApi().post('admin/theme/set', { theme: short })
  }, {
    message: isBuiltinTheme(short)
      ? '已恢复内置 Emerald 主题。'
      : '主题已启用，刷新首页即可查看。',
    onCommitted: () => {
      if (disposed || !isSameActiveSession(sessionGen, auth.loggedIn))
        return
      pendingUncertainSettings.value = null
      settingsValidationError.value = ''
      settingsSyncMismatch.value = false
      settingsAction.clearFeedback()
      savedSettingsBaseline.value = null
      settingsDraft.value = '{}'
      if (listing.value) {
        listing.value = {
          ...listing.value,
          active: short,
        }
      }
    },
  })
}

function activate(theme: ThemeManifest, event?: MouseEvent): void {
  if (busy.value || !listing.value || isActiveTheme(theme, listing.value.active))
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  draftGuard.requestSwitch(
    theme.short,
    themeDisplayName(theme),
    () => {
      void performActivate(theme.short)
    },
    triggerEl,
  )
}

async function saveSettings(): Promise<void> {
  if (!canSaveSettings.value || !savedSettingsBaseline.value || busy.value)
    return
  const targetTheme = savedSettingsBaseline.value.theme
  if (isBuiltinTheme(targetTheme))
    return
  loadError.value = ''
  const parsed = parseThemeSettingsJson(settingsDraft.value)
  if (!parsed.ok) {
    settingsValidationError.value = parsed.error
    settingsSuccess.value = ''
    return
  }
  settingsValidationError.value = ''
  pendingUncertainSettings.value = null
  if (deleteOutcome.value === 'saved')
    deleteAction.clearFeedback()
  const sessionGen = getSessionGeneration()
  const submittedValue = parsed.value
  const result = await settingsAction.run(async () => {
    await getSharedApi().post(`admin/theme/settings?theme=${encodeURIComponent(targetTheme)}`, submittedValue)
  }, {
    message: '主题设置已保存。',
    onCommitted: () => {
      if (disposed || !isSameActiveSession(sessionGen, auth.loggedIn))
        return
      const formatted = formatThemeSettingsJson(submittedValue)
      savedSettingsBaseline.value = {
        theme: targetTheme,
        value: submittedValue,
      }
      settingsSyncMismatch.value = false
      settingsDraft.value = formatted
    },
  })
  if (result === 'uncertain' && !disposed && isSameActiveSession(sessionGen, auth.loggedIn)) {
    pendingUncertainSettings.value = {
      theme: targetTheme,
      submitted: submittedValue,
      message: settingsError.value,
      resyncError: '',
    }
  }
}

async function resyncThemeAction(): Promise<void> {
  await themeAction.resync('已重新同步主题列表。')
}

async function resyncSettings(): Promise<void> {
  if (busy.value)
    return
  settingsValidationError.value = ''
  const sessionGen = getSessionGeneration()
  const pending = pendingUncertainSettings.value
  if (pending)
    pending.resyncError = ''
  const ok = await settingsAction.resync({
    verify: () => {
      if (disposed || !isSameActiveSession(sessionGen, auth.loggedIn))
        return { resolved: false, error: '' }
      if (settingsSyncMismatch.value)
        return { resolved: false, error: SETTINGS_MISMATCH_MESSAGE }
      if (!pending)
        return { resolved: true, message: '已重新同步主题设置。' }

      pendingUncertainSettings.value = null
      const current = savedSettingsBaseline.value
      if (current?.theme !== pending.theme) {
        return {
          resolved: true,
          message: '活动主题已切换，无法核实原主题设置是否生效。',
        }
      }
      if (sameJsonValue(pending.submitted, current.value)) {
        return {
          resolved: true,
          message: hasUnsavedSettings.value
            ? '已核实：上次提交的主题设置已生效，之后的修改仍未保存。'
            : '已核实：主题设置已在服务端生效。',
        }
      }
      return {
        resolved: true,
        message: '已同步最新状态：服务端主题设置与刚才提交不一致，已保留当前输入，请核对后再决定是否重新保存。',
      }
    },
  })
  if (!disposed && !ok && settingsResyncError.value && isSameActiveSession(sessionGen, auth.loggedIn) && pendingUncertainSettings.value)
    pendingUncertainSettings.value.resyncError = settingsResyncError.value
}

function openRemove(theme: ThemeManifest): void {
  if (busy.value || !listing.value || !canDeleteTheme(theme, listing.value.active))
    return
  loadError.value = ''
  deleteSuggestsResync.value = false
  if (deleteOutcome.value === 'failed' || deleteOutcome.value === 'saved')
    deleteAction.clearFeedback()
  if (!themeNeedsResync.value)
    themeAction.clearFeedback()
  removingTarget.value = {
    short: theme.short,
    name: themeDisplayName(theme),
  }
}

function closeRemove(): void {
  if (busy.value)
    return
  removingTarget.value = null
  deleteSuggestsResync.value = false
  if (deleteOutcome.value === 'failed')
    deleteAction.clearFeedback()
}

async function removeTheme(): Promise<void> {
  if (!removingTarget.value || activeRemovingUncertain.value || removingTargetBlockedReason.value || busy.value)
    return
  const sessionGen = getSessionGeneration()
  const { short, name } = removingTarget.value
  deleteSuggestsResync.value = false
  let failureStatus: number | undefined
  const result = await deleteAction.run(async () => {
    try {
      await getSharedApi().post('admin/theme/delete', { theme: short })
    }
    catch (cause) {
      if (cause instanceof ApiError)
        failureStatus = cause.statusCode
      throw cause
    }
  }, {
    message: `已删除主题「${name}」（${short}）。`,
    riskyWrite: true,
    isUncertainError: isUncertainThemeDeleteError,
    uncertainMessage: detail => `删除主题「${name}」（${short}）结果未确认（${detail}）。请先重新同步核对已安装主题列表，勿直接重复提交。`,
    onCommitted: () => {
      if (!isSameActiveSession(sessionGen, auth.loggedIn))
        return
      removingTarget.value = null
      deleteSuggestsResync.value = false
      unlockUncertainDelete(short)
      if (listing.value) {
        listing.value = {
          ...listing.value,
          themes: listing.value.themes.filter(item => item.short !== short),
        }
      }
    },
  })
  if (result === 'failed' && (failureStatus === 404 || failureStatus === 409))
    deleteSuggestsResync.value = true
  if (result === 'uncertain') {
    setThemeDeleteUncertainLock(sessionGen, auth.loggedIn, {
      short,
      name,
      message: deleteError.value,
      resyncError: '',
    })
  }
}

async function resyncDelete(entry?: PendingUncertainThemeDeleteLock): Promise<void> {
  if (busy.value)
    return
  if (!entry) {
    const synced = await deleteAction.resync('已重新同步主题列表。')
    if (!disposed && synced)
      deleteSuggestsResync.value = false
    return
  }
  const sessionGen = getSessionGeneration()
  entry.resyncError = ''
  const ok = await deleteAction.resync({
    verify: () => {
      if (disposed || !listing.value || !isSameActiveSession(sessionGen, auth.loggedIn)) {
        return {
          resolved: false,
          error: '',
        }
      }
      const verified = verifyThemeDeleteResync(entry.short, entry.name, listing.value)
      if (!verified) {
        return {
          resolved: false,
          error: '',
        }
      }
      unlockUncertainDelete(entry.short)
      if (verified.deleted && removingTarget.value?.short === entry.short)
        removingTarget.value = null
      deleteSuggestsResync.value = false
      return {
        resolved: true,
        message: verified.message,
      }
    },
  })
  if (!disposed && !ok && deleteResyncError.value && isSameActiveSession(sessionGen, auth.loggedIn)) {
    const lock = getThemeDeleteUncertainLock(entry.short)
    if (lock)
      lock.resyncError = deleteResyncError.value
  }
}

onMounted(() => void reloadInitial())
onBeforeUnmount(() => {
  disposed = true
  unregisterDraft?.()
})
</script>

<template>
  <section class="space-y-4" aria-labelledby="themes-title">
    <div class="space-y-1">
      <h2 id="themes-title" class="text-lg font-semibold tracking-tight">
        主题管理
      </h2>
      <p class="text-sm text-muted-foreground">
        仅管理前台主题切换、受信任主题包安装与未启用第三方主题删除，不改变后台样式；内置 Emerald 为默认主题且不可删除。
      </p>
    </div>

    <div v-if="loadError" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
      <p role="alert" class="text-sm text-destructive">
        {{ loadError }}
      </p>
      <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="reloadInitial">
        重新同步
      </Button>
    </div>
    <div v-if="themeError" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
      <p role="alert" class="text-sm text-destructive">
        {{ themeError }}
      </p>
      <Button v-if="themeNeedsResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncThemeAction">
        重新同步
      </Button>
    </div>
    <p v-if="themeSuccess" role="status" class="rounded-xl border border-border/80 bg-card px-3.5 py-2.5 text-sm text-success">
      {{ themeSuccess }}
    </p>
    <div v-if="showTopSettingsMismatchAlert" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
      <p role="alert" class="text-sm text-destructive">
        {{ formatPendingAlert(SETTINGS_MISMATCH_MESSAGE, settingsResyncError) }}
      </p>
      <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncSettings">
        重新同步
      </Button>
    </div>
    <div v-if="showListDeleteRefreshAlert" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
      <p role="alert" class="text-sm text-destructive">
        {{ deleteError }}
      </p>
      <Button v-if="deleteNeedsResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncDelete()">
        重新同步
      </Button>
    </div>
    <div v-if="removingTarget === null && activeDeleteLocks.length" class="space-y-2">
      <div v-for="entry in activeDeleteLocks" :key="entry.short" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
        <p role="alert" class="text-sm text-destructive">
          {{ formatPendingAlert(entry.message, entry.resyncError) }}
        </p>
        <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncDelete(entry)">
          重新同步
        </Button>
      </div>
    </div>
    <p v-if="removingTarget === null && deleteSuccess" role="status" class="rounded-xl border border-border/80 bg-card px-3.5 py-2.5 text-sm text-success">
      {{ deleteSuccess }}
    </p>

    <ul v-if="listing" aria-label="已安装主题列表" class="divide-y divide-border/70 overflow-hidden rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
      <li v-for="theme in listing.themes" :key="theme.short" class="flex flex-wrap items-center justify-between gap-3 px-4 py-3.5">
        <div class="min-w-0 flex-1 space-y-0.5">
          <h3 class="break-words font-medium text-foreground">
            {{ themeDisplayName(theme) }}
          </h3>
          <p class="text-xs text-muted-foreground">
            {{ themeSubtitle(theme) }}
          </p>
          <p v-if="theme.description" class="pt-1 text-xs text-muted-foreground">
            {{ localizedThemeValue(theme.description) }}
          </p>
          <p v-if="themeProtectionNote(theme, listing.active)" class="pt-0.5 text-xs text-muted-foreground">
            {{ themeProtectionNote(theme, listing.active) }}
          </p>
        </div>
        <div class="flex shrink-0 flex-wrap items-center gap-2">
          <span
            v-if="isActiveTheme(theme, listing.active)"
            class="inline-flex items-center gap-1.5 rounded-full bg-emerald-500/12 px-3 py-1 text-xs font-medium text-emerald-800 dark:bg-emerald-500/15 dark:text-emerald-300"
          >
            <span class="size-1.5 rounded-full bg-emerald-600 dark:bg-emerald-400" aria-hidden="true" />
            当前使用
          </span>
          <Button v-else type="button" variant="outline" class="min-h-11" :disabled="busy" @click="activate(theme, $event)">
            启用主题
          </Button>
          <Button
            v-if="canDeleteTheme(theme, listing.active)"
            type="button"
            variant="outline"
            class="min-h-11"
            :disabled="busy || Boolean(getThemeDeleteUncertainLock(theme.short))"
            @click="openRemove(theme)"
          >
            删除主题
          </Button>
        </div>
      </li>
    </ul>
    <p v-else class="text-sm text-muted-foreground" role="status">
      正在读取主题列表…
    </p>

    <div class="rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
      <button
        type="button"
        class="flex min-h-12 w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-accent/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        :aria-expanded="installExpanded"
        aria-controls="admin-theme-install-panel"
        @click="installExpanded = !installExpanded"
      >
        <span class="flex items-center gap-2 text-sm font-medium">
          <Icon
            icon="lucide:chevron-down"
            class="size-4 text-muted-foreground transition-transform"
            :class="installExpanded ? 'rotate-0' : '-rotate-90'"
            aria-hidden="true"
          />
          安装主题包
        </span>
        <span v-if="!installExpanded" class="text-xs text-muted-foreground">
          上传 ZIP · 需同源脚本信任确认
        </span>
        <span
          v-else
          class="shrink-0 rounded-full border px-2.5 py-0.5 text-xs font-medium"
          :class="selectedFile && trusted
            ? 'border-emerald-600/40 bg-emerald-500/10 text-emerald-800 dark:text-emerald-300'
            : 'border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300'"
        >
          {{ selectedFile && trusted ? '已满足双条件' : '待满足双条件' }}
        </span>
      </button>

      <div v-show="installExpanded" id="admin-theme-install-panel" class="space-y-4 border-t border-border/70 p-4">
        <div class="space-y-1 rounded-lg border border-amber-500/40 bg-amber-50/70 px-3.5 py-3 text-xs text-amber-950 dark:bg-amber-500/10 dark:text-amber-200">
          <p class="font-semibold">
            同源脚本风险提示
          </p>
          <p class="leading-relaxed">
            Komari 主题在 Senlun 域名下运行，其 JavaScript 与本应用同源；请仅安装可信发布者的主题。
          </p>
        </div>

        <div class="space-y-2">
          <label for="theme-zip-input" class="block text-sm font-medium">
            主题 ZIP
          </label>
          <label
            for="theme-zip-input"
            class="flex min-h-14 cursor-pointer flex-wrap items-center gap-3 rounded-lg border border-dashed border-border bg-muted/20 px-3.5 py-2.5 text-sm transition-colors hover:bg-muted/40 focus-within:ring-2 focus-within:ring-ring"
            :class="busy ? 'pointer-events-none opacity-50' : ''"
          >
            <input
              id="theme-zip-input"
              ref="fileInputRef"
              type="file"
              accept=".zip,application/zip"
              class="sr-only"
              :disabled="busy"
              @change="chooseFile"
            >
            <span class="inline-flex min-h-9 items-center rounded-md border border-border bg-background px-3 text-sm font-medium text-foreground shadow-2xs">
              选择 ZIP 文件
            </span>
            <span class="min-w-0 truncate text-xs text-muted-foreground">
              {{ selectedFile ? selectedFile.name : '未选择文件' }}
            </span>
          </label>
          <p class="text-xs text-muted-foreground">
            ZIP 上限 16 MiB，根目录需包含 <code class="rounded bg-muted px-1 py-0.5 font-mono">komari-theme.json</code> 与 <code class="rounded bg-muted px-1 py-0.5 font-mono">dist/index.html</code>。
          </p>
        </div>

        <label class="flex min-h-11 cursor-pointer items-center gap-2 text-sm">
          <input v-model="trusted" type="checkbox" class="size-4 accent-primary" :disabled="busy">
          我信任该主题的发布者及其 JavaScript 代码
        </label>

        <div class="flex flex-wrap items-center justify-between gap-3 border-t border-border/70 pt-3">
          <span class="text-xs text-muted-foreground">
            {{ !selectedFile || !trusted ? '需选择 ZIP 并勾选信任' : '已满足安装条件' }}
          </span>
          <Button type="button" class="min-h-11" :disabled="busy || !selectedFile || !trusted" @click="install">
            {{ busy ? '正在处理…' : '安装主题' }}
          </Button>
        </div>
      </div>
    </div>

    <div v-if="activeThirdPartyTheme || hasUnsavedSettings" class="space-y-3 rounded-xl border border-border/80 bg-card p-4 text-card-foreground shadow-2xs">
      <div>
        <h3 class="text-sm font-semibold">
          当前主题设置
        </h3>
        <p class="mt-1 text-xs text-muted-foreground">
          根据主题清单中的默认值生成；保存前请确认字段含义。仅接受 JSON 对象，最多 16 KiB。
        </p>
      </div>
      <label class="grid gap-1.5 text-sm">
        设置 JSON
        <textarea v-model="settingsDraft" class="min-h-40 w-full rounded-md border border-input bg-background p-3 font-mono text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" spellcheck="false" :disabled="busy" :readonly="!hasLoadedSettingsForActive" />
      </label>
      <div class="flex flex-wrap items-center justify-between gap-3 border-t border-border/70 pt-3">
        <div class="min-w-0">
          <p v-if="hasUnsavedSettings" role="status" class="flex items-center gap-2 text-sm text-amber-800 dark:text-amber-300">
            <span class="size-2 shrink-0 rounded-full bg-amber-500" aria-hidden="true" />
            有未保存修改；切换主题或离开前会提示确认。
          </p>
          <p v-else-if="!hasLoadedSettingsForActive" class="text-xs text-muted-foreground">
            尚未同步当前活动主题设置，请先重新同步后再编辑或保存。
          </p>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <Button v-if="showSettingsResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncSettings">
            重新同步
          </Button>
          <Button type="button" class="min-h-11" :disabled="busy || !canSaveSettings" @click="saveSettings">
            {{ settingsBusy ? '正在保存…' : '保存主题设置' }}
          </Button>
        </div>
      </div>
      <p v-if="settingsValidationError" role="alert" class="text-sm text-destructive">
        {{ settingsValidationError }}
      </p>
      <p v-if="settingsAlert" role="alert" class="text-sm text-destructive">
        {{ settingsAlert }}
      </p>
      <p v-if="settingsSuccess" role="status" class="text-sm text-success">
        {{ settingsSuccess }}
      </p>
    </div>

    <Dialog :open="draftGuardOpen" @update:open="value => { if (!value) cancelDraftGuard() }">
      <DialogContent @close-auto-focus="restoreDraftGuardFocus">
        <DialogHeader>
          <DialogTitle>放弃未保存修改？</DialogTitle>
          <DialogDescription v-if="draftGuardSwitchTarget">
            切换到主题「{{ draftGuardSwitchTarget }}」会丢弃当前主题设置的未保存修改，不会保存任何更改。
          </DialogDescription>
          <DialogDescription v-else>
            离开主题管理栏目会丢弃当前主题设置的未保存修改，不会保存任何更改。
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button type="button" variant="outline" class="min-h-11" @click="cancelDraftGuard">
            取消，继续编辑
          </Button>
          <Button type="button" variant="destructive" class="min-h-11" @click="confirmDraftGuard">
            {{ draftGuardConfirmLabel }}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>

    <Dialog :open="removingTarget !== null" @update:open="value => { if (!value) closeRemove() }">
      <DialogContent :show-close="!busy" @interact-outside="event => { if (busy) event.preventDefault() }" @escape-key-down="event => { if (busy) event.preventDefault() }">
        <DialogHeader>
          <DialogTitle>删除主题</DialogTitle>
          <DialogDescription>
            确认删除第三方主题「{{ removingTarget?.name }}」（标识：{{ removingTarget?.short }}）？此操作会从服务器永久移除该主题包文件及其独立主题设置（settings.json），且无法撤销。
          </DialogDescription>
        </DialogHeader>
        <p class="text-sm text-muted-foreground">
          不会影响站点设置、节点监控数据、告警规则或当前正在使用的主题；如需再次使用，可重新上传主题 ZIP（届时将恢复为默认设置）。
        </p>
        <p v-if="removingTargetBlockedReason" role="alert" class="text-sm text-destructive">
          {{ removingTargetBlockedReason }}
        </p>
        <p v-else-if="activeRemovingUncertain" role="alert" class="text-sm text-destructive">
          {{ formatPendingAlert(activeRemovingUncertain.message, activeRemovingUncertain.resyncError) }}
        </p>
        <p v-else-if="removingTarget && deleteError" role="alert" class="text-sm text-destructive">
          {{ deleteError }}
        </p>
        <p v-if="removingTarget && !removingTargetBlockedReason && !activeRemovingUncertain && deleteSuccess" role="status" class="text-sm text-success">
          {{ deleteSuccess }}
        </p>
        <DialogFooter>
          <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="closeRemove">
            取消
          </Button>
          <Button
            v-if="removingTarget && showDialogResync && !removingTargetBlockedReason"
            type="button"
            variant="outline"
            class="min-h-11"
            :disabled="busy"
            @click="resyncDelete(activeRemovingUncertain ?? undefined)"
          >
            重新同步
          </Button>
          <Button
            type="button"
            variant="destructive"
            class="min-h-11"
            :disabled="busy || Boolean(activeRemovingUncertain) || Boolean(removingTargetBlockedReason)"
            @click="removeTheme"
          >
            {{ deleteBusy ? '正在删除…' : '确认删除主题' }}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </section>
</template>
