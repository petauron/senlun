<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue'
import type { RouteLocationNormalized } from 'vue-router'
import type { AlertRule, Incident, ManagedNode, NotificationChannel } from '@/utils/admin'
import type { AlertChannelSummary, NodeScopeMode, NodeTargetScopeSummary } from '@/utils/adminEditing'
import type { AlertConfigDeleteKind, PendingUncertainConfigDeleteLock } from '@/utils/adminUncertain'
import { Icon } from '@iconify/vue'
import { computed, inject, nextTick, onBeforeUnmount, ref, watch } from 'vue'
import AdminNodeScopeSelector from '@/components/admin/AdminNodeScopeSelector.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import SelectControl from '@/components/ui/SelectControl.vue'
import { useAdminAction } from '@/composables/useAdminAction'
import { ADMIN_DRAFT_REGISTRY_KEY, useAdminDraftGuard } from '@/composables/useAdminDraftGuard'
import { useAuthStore } from '@/stores/auth'
import {
  buildAssignableNodes,
  buildSelectableChannels,
  cloneAlertRule,
  cloneNotificationChannel,
  createClientUuid,
  effectiveScopedNodeIds,
  focusAndRevealElement,
  initialNodeScopeMode,
  isAlertRuleDraftDirty,
  isChannelDraftDirty,
  isEditorFocusActive,
  pruneMissingChannels,
  requiresGlobalScopeConfirmation,
  scrollAndFocusHeading,
  shouldGuardGlobalScope,
  shouldRestoreClosedEditorFocus,
  summarizeAlertChannels,
  summarizeNodeTargetScope,
  validateAlertDraftChannels,
  validateScopedNodeSelection,
} from '@/utils/adminEditing'
import {
  alertConfigDeleteUncertainLocks,
  isSameActiveSession,
  setAlertConfigDeleteUncertainLock,
} from '@/utils/adminUncertain'
import { getSharedApi } from '@/utils/api'
import { trafficSelectionDetails } from '@/utils/nodeHelpers'
import { getSessionGeneration } from '@/utils/session'

interface PendingUncertainChannelSave {
  targetId: string
  wasExisting: boolean
  name: string
  enabled: boolean
  urlChanged: boolean
  revision: number
  message: string
  resyncError: string
}

interface PendingUncertainRuleSave {
  targetId: string
  wasExisting: boolean
  name: string
  submitted: AlertRule
  revision: number
  message: string
  resyncError: string
}

interface PendingAlertRemoveTarget {
  kind: AlertConfigDeleteKind
  id: string
  name: string
}

const props = defineProps<{ channels: NotificationChannel[], rules: AlertRule[], incidents: Incident[], failures: { happened_at_unix_ms: number, subject: string }[], nodes: ManagedNode[], refresh: () => Promise<void> }>()
const emit = defineEmits<{ channelDeleted: [id: string], ruleDeleted: [id: string] }>()
const auth = useAuthStore()
const draftRegistry = inject(ADMIN_DRAFT_REGISTRY_KEY, null)

function emptyChannel(): NotificationChannel {
  return {
    id: '',
    name: '',
    kind: 'webhook',
    url: '',
    enabled: false,
  }
}

function emptyRule(): AlertRule {
  return {
    id: '',
    name: '',
    metric: 'offline',
    threshold: 0,
    duration_seconds: 120,
    cooldown_seconds: 900,
    node_ids: [],
    channel_ids: [],
    enabled: true,
  }
}

type AlertsViewTab = 'rules' | 'channels' | 'incidents'
type AlertsEditorFocusOrigin = { kind: 'create' } | { kind: 'item', id: string }

const activeTab = ref<AlertsViewTab>('rules')
const ruleEditorOpen = ref(false)
const channelEditorOpen = ref(false)
const sectionHeadingRef = ref<HTMLElement | null>(null)
const createRuleButtonRef = ref<HTMLElement | null>(null)
const createChannelButtonRef = ref<HTMLElement | null>(null)
const ruleEditorSectionRef = ref<HTMLElement | null>(null)
const channelEditorSectionRef = ref<HTMLElement | null>(null)
const ruleEditButtonEls = new Map<string, HTMLElement>()
const channelEditButtonEls = new Map<string, HTMLElement>()
let ruleReturnOrigin: AlertsEditorFocusOrigin | null = null
let channelReturnOrigin: AlertsEditorFocusOrigin | null = null

const channel = ref<NotificationChannel>(emptyChannel())
const channelBaseline = ref<NotificationChannel>(emptyChannel())
const pendingNewChannelId = ref('')
const seenPendingNewChannelId = ref('')
const removedChannelName = ref('')
const channelEditRevision = ref(0)
const pendingUncertainChannelSave = ref<PendingUncertainChannelSave | null>(null)
const channelFormHeadingRef = ref<HTMLElement | null>(null)

const rule = ref<AlertRule>(emptyRule())
const ruleBaseline = ref<AlertRule>(emptyRule())
const ruleScopeMode = ref<NodeScopeMode>('scoped')
const ruleSelectorResetNonce = ref(0)
const pendingNewRuleId = ref('')
const seenPendingNewRuleId = ref('')
const removedRuleName = ref('')
const unverifiedScopedRuleTarget = ref<{ id: string, nodeIds: string[], enabled: boolean } | null>(null)
const ruleEditRevision = ref(0)
const confirmGlobalScope = ref(false)
const pendingUncertainRuleSave = ref<PendingUncertainRuleSave | null>(null)
const ruleValidationError = ref('')
const ruleFormHeadingRef = ref<HTMLElement | null>(null)

const refreshBusy = ref(false)
const removingTarget = ref<PendingAlertRemoveTarget | null>(null)
const lastDeleteKind = ref<AlertConfigDeleteKind | null>(null)
const pendingDeleteLocks = alertConfigDeleteUncertainLocks

const channelAction = useAdminAction(props.refresh)
const ruleAction = useAdminAction(props.refresh)
const deleteAction = useAdminAction(props.refresh)

const {
  busy: channelBusy,
  error: channelError,
  resyncError: channelResyncError,
  success: channelSuccess,
  needsResync: channelNeedsResync,
} = channelAction
const {
  busy: ruleBusy,
  error: ruleError,
  resyncError: ruleResyncError,
  success: ruleSuccess,
  needsResync: ruleNeedsResync,
} = ruleAction
const {
  busy: deleteBusy,
  error: deleteError,
  resyncError: deleteResyncError,
  success: deleteSuccess,
  outcome: deleteOutcome,
  needsResync: deleteNeedsResync,
} = deleteAction

const busy = computed(() => channelBusy.value || ruleBusy.value || deleteBusy.value || refreshBusy.value)
const ruleBaselineScopeMode = computed(() => initialNodeScopeMode(ruleBaseline.value))
const hasUnsavedChannel = computed(() => isChannelDraftDirty(channel.value, channelBaseline.value))
const hasUnsavedRule = computed(() => isAlertRuleDraftDirty(
  rule.value,
  ruleBaseline.value,
  confirmGlobalScope.value,
  ruleScopeMode.value,
  ruleBaselineScopeMode.value,
))
const hasAnyUnsavedChanges = computed(() => hasUnsavedChannel.value || hasUnsavedRule.value)
const effectiveChannelId = computed(() => channel.value.id || pendingNewChannelId.value)
const effectiveRuleId = computed(() => rule.value.id || pendingNewRuleId.value)
const liveEditingRule = computed(() => effectiveRuleId.value
  ? props.rules.find(item => item.id === effectiveRuleId.value)
  : undefined)
const editingChannelMissing = computed(() => Boolean(channel.value.id) && !props.channels.some(item => item.id === channel.value.id))
const editingRuleMissing = computed(() => Boolean(rule.value.id) && !props.rules.some(item => item.id === rule.value.id))

// Combine latest GET snapshot with any still-unverified scoped submission for the same ID so neither stale GET nor 400 retries can bypass #312.
const matchingUnverifiedRuleScope = computed(() => {
  const pending = unverifiedScopedRuleTarget.value
  if (!pending || !effectiveRuleId.value || pending.id !== effectiveRuleId.value)
    return null
  return pending
})
const persistedRuleBaseScope = computed(() => {
  if (liveEditingRule.value)
    return liveEditingRule.value
  if (rule.value.id)
    return ruleBaseline.value
  return undefined
})
const persistedNodeIds = computed(() => {
  const ids = new Set<string>()
  if (persistedRuleBaseScope.value) {
    for (const id of persistedRuleBaseScope.value.node_ids)
      ids.add(id)
  }
  if (matchingUnverifiedRuleScope.value) {
    for (const id of matchingUnverifiedRuleScope.value.nodeIds)
      ids.add(id)
  }
  return Array.from(ids)
})
const guardGlobalScope = computed(() => {
  if (persistedRuleBaseScope.value && shouldGuardGlobalScope(persistedRuleBaseScope.value))
    return true
  if (matchingUnverifiedRuleScope.value)
    return true
  return false
})
const persistedRuleScopeSignature = computed(() => {
  const basePart = persistedRuleBaseScope.value
    ? `${persistedRuleBaseScope.value.id}|${persistedRuleBaseScope.value.enabled ? '1' : '0'}|${[...persistedRuleBaseScope.value.node_ids].sort().join(',')}`
    : ''
  const unverifiedPart = matchingUnverifiedRuleScope.value
    ? `${matchingUnverifiedRuleScope.value.id}|${matchingUnverifiedRuleScope.value.enabled ? '1' : '0'}|${[...matchingUnverifiedRuleScope.value.nodeIds].sort().join(',')}`
    : ''
  return `${basePart}::${unverifiedPart}`
})

const dirtyDraftSummary = computed(() => {
  if (hasUnsavedChannel.value && hasUnsavedRule.value)
    return '通知渠道与告警规则'
  if (hasUnsavedChannel.value)
    return '通知渠道'
  if (hasUnsavedRule.value)
    return '告警规则'
  return ''
})

const assignableNodes = computed(() => buildAssignableNodes(props.nodes, rule.value.node_ids, persistedNodeIds.value))
const selectableChannels = computed(() => buildSelectableChannels(props.channels, rule.value.channel_ids))
const hasMissingChannels = computed(() => selectableChannels.value.some(item => item.missing))
const needsGlobalConfirmation = computed(() => requiresGlobalScopeConfirmation(
  guardGlobalScope.value,
  ruleScopeMode.value,
  rule.value.enabled,
))

const channelAlert = computed(() => {
  const pending = pendingUncertainChannelSave.value
  if (pending) {
    return pending.resyncError
      ? `${pending.message}（重新同步失败：${pending.resyncError}）`
      : pending.message
  }
  return channelError.value
})
const showChannelResync = computed(() => channelNeedsResync.value || Boolean(pendingUncertainChannelSave.value))

const ruleAlert = computed(() => {
  const pending = pendingUncertainRuleSave.value
  if (pending) {
    return pending.resyncError
      ? `${pending.message}（重新同步失败：${pending.resyncError}）`
      : pending.message
  }
  return ruleError.value
})
const showRuleResync = computed(() => ruleNeedsResync.value || Boolean(pendingUncertainRuleSave.value))

const channelDeleteLocks = computed(() => Object.values(pendingDeleteLocks.value).filter(item => item.kind === 'channels'))
const ruleDeleteLocks = computed(() => Object.values(pendingDeleteLocks.value).filter(item => item.kind === 'alert-rules'))

const activeRemovingUncertain = computed(() => {
  const target = removingTarget.value
  if (!target)
    return null
  return pendingDeleteLocks.value[`${target.kind}:${target.id}`] ?? null
})

const removingTargetInvalidReason = computed(() => {
  const target = removingTarget.value
  if (!target)
    return ''
  if (target.kind === 'channels' && !props.channels.some(item => item.id === target.id))
    return `通知渠道「${target.name}」在最新同步中已不存在，本次确认已失效，无法执行。`
  if (target.kind === 'alert-rules' && !props.rules.some(item => item.id === target.id))
    return `告警规则「${target.name}」在最新同步中已不存在，本次确认已失效，无法执行。`
  return ''
})

const removingDraftWarning = computed(() => {
  const target = removingTarget.value
  if (!target || removingTargetInvalidReason.value)
    return ''
  if (target.kind === 'channels' && effectiveChannelId.value === target.id && hasUnsavedChannel.value)
    return '当前通知渠道表单中针对此渠道的未保存修改也会一并丢弃（不影响告警规则草稿）。'
  if (target.kind === 'alert-rules' && effectiveRuleId.value === target.id && hasUnsavedRule.value)
    return '当前告警规则表单中针对此规则的未保存修改也会一并丢弃（不影响通知渠道草稿）。'
  return ''
})

const removingDialogTitle = computed(() => removingTarget.value?.kind === 'channels'
  ? '删除通知渠道'
  : '删除告警规则')

const removingConfirmLabel = computed(() => {
  if (deleteBusy.value)
    return '正在删除…'
  return removingTarget.value?.kind === 'channels'
    ? '确认删除通知渠道'
    : '确认删除告警规则'
})

const showChannelDeleteRefreshAlert = computed(() => removingTarget.value === null
  && lastDeleteKind.value === 'channels'
  && deleteOutcome.value === 'refresh_failed'
  && Boolean(deleteError.value))

const showRuleDeleteRefreshAlert = computed(() => removingTarget.value === null
  && lastDeleteKind.value === 'alert-rules'
  && deleteOutcome.value === 'refresh_failed'
  && Boolean(deleteError.value))

const metricLabels = {
  offline: '节点离线',
  cpu: 'CPU 使用率',
  memory: '内存使用率',
  disk: '磁盘使用率',
  traffic: '所选来源流量额度使用率',
  expiry: '到期提醒',
}
const metricOptions = Object.entries(metricLabels).map(([value, label]) => ({ value, label }))
const metricLabel = (metric: keyof typeof metricLabels) => metricLabels[metric]
const alertTabs: { id: AlertsViewTab, label: string }[] = [
  { id: 'rules', label: '告警规则' },
  { id: 'channels', label: '通知渠道' },
  { id: 'incidents', label: '告警事件' },
]

function formatRuleCondition(item: AlertRule): string {
  const base = metricLabel(item.metric)
  if (item.metric === 'offline')
    return `${base} · 持续 ${item.duration_seconds} 秒 · 冷却 ${item.cooldown_seconds} 秒`
  if (item.metric === 'expiry')
    return `${base} ≤ ${item.threshold} 天 · 持续 ${item.duration_seconds} 秒 · 冷却 ${item.cooldown_seconds} 秒`
  return `${base} ≥ ${item.threshold}% · 持续 ${item.duration_seconds} 秒 · 冷却 ${item.cooldown_seconds} 秒`
}

function tabCount(tab: AlertsViewTab): number {
  if (tab === 'rules')
    return props.rules.length
  if (tab === 'channels')
    return props.channels.length
  return props.incidents.length
}

function tabHasAttention(tab: AlertsViewTab): boolean {
  if (tab === 'rules')
    return hasUnsavedRule.value || ruleDeleteLocks.value.length > 0 || Boolean(pendingUncertainRuleSave.value)
  if (tab === 'channels')
    return hasUnsavedChannel.value || channelDeleteLocks.value.length > 0 || Boolean(pendingUncertainChannelSave.value)
  return props.failures.length > 0
}

function handleTabKeydown(index: number, event: KeyboardEvent): void {
  let nextIndex = -1
  if (event.key === 'ArrowRight')
    nextIndex = (index + 1) % alertTabs.length
  else if (event.key === 'ArrowLeft')
    nextIndex = (index - 1 + alertTabs.length) % alertTabs.length
  else if (event.key === 'Home')
    nextIndex = 0
  else if (event.key === 'End')
    nextIndex = alertTabs.length - 1
  if (nextIndex < 0)
    return
  event.preventDefault()
  const nextTab = alertTabs[nextIndex]!
  activeTab.value = nextTab.id
  void nextTick(() => document.getElementById(`alerts-tab-${nextTab.id}`)?.focus())
}
const thresholdLabel = computed(() => rule.value.metric === 'expiry'
  ? '提前提醒（天）'
  : '阈值（%）')
const date = (value: number) => new Date(value).toLocaleString()
const nodeName = (id: string) => props.nodes.find(node => node.id === id)?.name ?? id
const incidentLabels: Record<string, string> = {
  pending: '等待持续条件',
  firing: '告警中',
  resolved: '已恢复',
  superseded: '已结束（不代表恢复）',
}
const incidentStatus = (status: string) => incidentLabels[status] ?? status

function formatPendingAlert(message: string, resyncFailure: string): string {
  return resyncFailure
    ? `${message}（重新同步失败：${resyncFailure}）`
    : message
}

function ruleScopeSummary(item: AlertRule): NodeTargetScopeSummary {
  return summarizeNodeTargetScope(item.node_ids, props.nodes)
}

function ruleChannelSummary(item: AlertRule): AlertChannelSummary {
  return summarizeAlertChannels(item.channel_ids, props.channels)
}

function resolveElement(el: Element | ComponentPublicInstance | null): HTMLElement | null {
  if (el instanceof HTMLElement)
    return el
  if (el && '$el' in el && el.$el instanceof HTMLElement)
    return el.$el
  return null
}

function setCreateRuleButtonRef(el: Element | ComponentPublicInstance | null): void {
  createRuleButtonRef.value = resolveElement(el)
}

function setCreateChannelButtonRef(el: Element | ComponentPublicInstance | null): void {
  createChannelButtonRef.value = resolveElement(el)
}

function setRuleEditButtonRef(id: string, el: Element | ComponentPublicInstance | null): void {
  const resolved = resolveElement(el)
  if (resolved)
    ruleEditButtonEls.set(id, resolved)
  else
    ruleEditButtonEls.delete(id)
}

function setChannelEditButtonRef(id: string, el: Element | ComponentPublicInstance | null): void {
  const resolved = resolveElement(el)
  if (resolved)
    channelEditButtonEls.set(id, resolved)
  else
    channelEditButtonEls.delete(id)
}

function focusChannelFormHeading(): void {
  void nextTick(() => scrollAndFocusHeading(channelFormHeadingRef.value))
}

function focusRuleFormHeading(): void {
  void nextTick(() => scrollAndFocusHeading(ruleFormHeadingRef.value))
}

function focusAfterRuleEditorClose(): void {
  const origin = ruleReturnOrigin
  ruleReturnOrigin = null
  void nextTick(() => {
    let candidate: HTMLElement | null = null
    if (origin?.kind === 'item')
      candidate = ruleEditButtonEls.get(origin.id) ?? null
    else if (origin?.kind === 'create')
      candidate = createRuleButtonRef.value
    if (candidate?.isConnected && !(candidate instanceof HTMLButtonElement && candidate.disabled)) {
      focusAndRevealElement(candidate)
      return
    }
    if (createRuleButtonRef.value?.isConnected && !(createRuleButtonRef.value instanceof HTMLButtonElement && createRuleButtonRef.value.disabled)) {
      focusAndRevealElement(createRuleButtonRef.value)
      return
    }
    focusAndRevealElement(sectionHeadingRef.value)
  })
}

function focusAfterChannelEditorClose(): void {
  const origin = channelReturnOrigin
  channelReturnOrigin = null
  void nextTick(() => {
    let candidate: HTMLElement | null = null
    if (origin?.kind === 'item')
      candidate = channelEditButtonEls.get(origin.id) ?? null
    else if (origin?.kind === 'create')
      candidate = createChannelButtonRef.value
    if (candidate?.isConnected && !(candidate instanceof HTMLButtonElement && candidate.disabled)) {
      focusAndRevealElement(candidate)
      return
    }
    if (createChannelButtonRef.value?.isConnected && !(createChannelButtonRef.value instanceof HTMLButtonElement && createChannelButtonRef.value.disabled)) {
      focusAndRevealElement(createChannelButtonRef.value)
      return
    }
    focusAndRevealElement(sectionHeadingRef.value)
  })
}

function applyResetChannel(clearFeedback = true): void {
  channel.value = emptyChannel()
  channelBaseline.value = emptyChannel()
  pendingNewChannelId.value = ''
  seenPendingNewChannelId.value = ''
  removedChannelName.value = ''
  pendingUncertainChannelSave.value = null
  if (clearFeedback)
    channelAction.clearFeedback()
}

function applyEditChannel(item: NotificationChannel, clearFeedback = true): void {
  channel.value = cloneNotificationChannel(item)
  channelBaseline.value = cloneNotificationChannel(item)
  pendingNewChannelId.value = ''
  seenPendingNewChannelId.value = ''
  removedChannelName.value = ''
  pendingUncertainChannelSave.value = null
  if (clearFeedback)
    channelAction.clearFeedback()
}

function markPendingNewChannelRemoved(removedId: string, displayName: string): void {
  if (!channel.value.id && pendingNewChannelId.value === removedId) {
    channel.value.id = removedId
    removedChannelName.value = displayName
    pendingNewChannelId.value = ''
    seenPendingNewChannelId.value = ''
    pendingUncertainChannelSave.value = null
  }
}

function applyResetRule(clearFeedback = true): void {
  rule.value = emptyRule()
  ruleBaseline.value = emptyRule()
  ruleScopeMode.value = 'scoped'
  ruleSelectorResetNonce.value++
  pendingNewRuleId.value = ''
  seenPendingNewRuleId.value = ''
  removedRuleName.value = ''
  unverifiedScopedRuleTarget.value = null
  confirmGlobalScope.value = false
  pendingUncertainRuleSave.value = null
  ruleValidationError.value = ''
  if (clearFeedback)
    ruleAction.clearFeedback()
}

function applyEditRule(item: AlertRule, clearFeedback = true): void {
  rule.value = cloneAlertRule(item)
  ruleBaseline.value = cloneAlertRule(item)
  ruleScopeMode.value = initialNodeScopeMode(item)
  ruleSelectorResetNonce.value++
  pendingNewRuleId.value = ''
  seenPendingNewRuleId.value = ''
  removedRuleName.value = ''
  unverifiedScopedRuleTarget.value = null
  confirmGlobalScope.value = false
  pendingUncertainRuleSave.value = null
  ruleValidationError.value = ''
  if (clearFeedback)
    ruleAction.clearFeedback()
}

function markPendingNewRuleRemoved(removedId: string, displayName: string): void {
  if (!rule.value.id && pendingNewRuleId.value === removedId) {
    rule.value.id = removedId
    removedRuleName.value = displayName
    pendingNewRuleId.value = ''
    seenPendingNewRuleId.value = ''
    unverifiedScopedRuleTarget.value = null
    pendingUncertainRuleSave.value = null
  }
}

watch(ruleScopeMode, (mode) => {
  if (mode !== 'all')
    confirmGlobalScope.value = false
})

watch(persistedRuleScopeSignature, (next, prev) => {
  if (next !== prev)
    confirmGlobalScope.value = false
})

watch(channel, () => {
  if (!refreshBusy.value)
    channelEditRevision.value++
}, { deep: true, flush: 'sync' })

watch(
  [
    rule,
    ruleScopeMode,
    confirmGlobalScope,
  ],
  () => {
    if (!refreshBusy.value)
      ruleEditRevision.value++
  },
  { deep: true, flush: 'sync' },
)

watch(
  () => props.channels,
  (channels) => {
    if (!channel.value.id) {
      if (pendingNewChannelId.value) {
        const created = channels.find(item => item.id === pendingNewChannelId.value)
        if (created) {
          seenPendingNewChannelId.value = pendingNewChannelId.value
        }
        else if (seenPendingNewChannelId.value === pendingNewChannelId.value) {
          if (!hasUnsavedChannel.value)
            applyResetChannel(false)
          else
            markPendingNewChannelRemoved(pendingNewChannelId.value, channel.value.name || pendingNewChannelId.value)
        }
      }
      return
    }
    const live = channels.find(item => item.id === channel.value.id)
    if (!live) {
      if (!hasUnsavedChannel.value) {
        applyResetChannel(false)
        channelEditorOpen.value = false
      }
      return
    }
    if (!hasUnsavedChannel.value) {
      applyEditChannel(live, false)
      return
    }
    if (!isChannelDraftDirty(channel.value, live))
      channelBaseline.value = cloneNotificationChannel(live)
  },
)

watch(
  () => props.rules,
  (rules) => {
    if (!rule.value.id) {
      if (pendingNewRuleId.value) {
        const created = rules.find(item => item.id === pendingNewRuleId.value)
        if (created) {
          seenPendingNewRuleId.value = pendingNewRuleId.value
        }
        else if (seenPendingNewRuleId.value === pendingNewRuleId.value) {
          if (!hasUnsavedRule.value)
            applyResetRule(false)
          else
            markPendingNewRuleRemoved(pendingNewRuleId.value, rule.value.name || pendingNewRuleId.value)
        }
      }
      return
    }
    const live = rules.find(item => item.id === rule.value.id)
    if (!live) {
      if (!hasUnsavedRule.value) {
        applyResetRule(false)
        ruleEditorOpen.value = false
      }
      return
    }
    if (!hasUnsavedRule.value) {
      applyEditRule(live, false)
      return
    }
    if (!isAlertRuleDraftDirty(rule.value, live, false, ruleScopeMode.value, initialNodeScopeMode(live)))
      ruleBaseline.value = cloneAlertRule(live)
  },
)

function isStayingOnAlertsSection(to: RouteLocationNormalized): boolean {
  return to.name === 'admin' && to.query.section === 'alerts'
}

const draftGuard = useAdminDraftGuard({
  isLoggedIn: () => auth.loggedIn,
  isDirty: () => hasAnyUnsavedChanges.value,
  isBusy: () => busy.value,
  isStayingInSameContext: isStayingOnAlertsSection,
})

const {
  pending: draftGuardPending,
  isOpen: draftGuardOpen,
  cancel: cancelDraftGuard,
  confirm: confirmDraftGuard,
  restoreFocus: restoreDraftGuardFocus,
} = draftGuard

const draftGuardDescription = computed(() => {
  const action = draftGuardPending.value
  if (!action)
    return ''
  if (action.kind === 'switch') {
    if (action.targetId.startsWith('channel:'))
      return `切换到 ${action.targetLabel} 会丢弃当前通知渠道表单未保存的修改，不会影响告警规则草稿。`
    return `切换到 ${action.targetLabel} 会丢弃当前告警规则表单未保存的修改，不会影响通知渠道草稿。`
  }
  const summary = dirtyDraftSummary.value || '当前表单'
  if (action.kind === 'refresh')
    return `刷新管理数据会丢弃当前未保存的${summary}修改，不会保存任何更改。`
  return `离开通知与告警栏目会丢弃当前未保存的${summary}修改，不会保存任何更改。`
})

const draftGuardConfirmLabel = computed(() => {
  const action = draftGuardPending.value
  if (!action)
    return '放弃修改并离开'
  if (action.kind === 'refresh')
    return '放弃修改并刷新'
  if (action.kind === 'switch')
    return '放弃修改并切换'
  return '放弃修改并离开'
})

const unregisterDraft = draftRegistry?.register({
  section: 'alerts',
  isDirty: () => hasAnyUnsavedChanges.value,
  isBusy: () => busy.value,
  requestRefresh: triggerEl => draftGuard.requestRefresh(async () => {
    const confirmedChannelId = channel.value.id
    const confirmedChannelRevision = channelEditRevision.value
    const confirmedRuleId = rule.value.id
    const confirmedRuleRevision = ruleEditRevision.value
    const hadDirtyChannel = hasUnsavedChannel.value
    const hadDirtyRule = hasUnsavedRule.value
    refreshBusy.value = true
    channelAction.clearFeedback()
    ruleAction.clearFeedback()
    try {
      await props.refresh()
      if (channel.value.id === confirmedChannelId && channelEditRevision.value === confirmedChannelRevision) {
        pendingUncertainChannelSave.value = null
        const liveChannel = confirmedChannelId
          ? props.channels.find(item => item.id === confirmedChannelId)
          : undefined
        if (liveChannel) {
          applyEditChannel(liveChannel, false)
        }
        else {
          applyResetChannel(false)
          channelEditorOpen.value = false
        }
      }
      if (rule.value.id === confirmedRuleId && ruleEditRevision.value === confirmedRuleRevision) {
        pendingUncertainRuleSave.value = null
        const liveRule = confirmedRuleId
          ? props.rules.find(item => item.id === confirmedRuleId)
          : undefined
        if (liveRule) {
          applyEditRule(liveRule, false)
        }
        else {
          applyResetRule(false)
          ruleEditorOpen.value = false
        }
      }
    }
    catch (cause) {
      const detail = cause instanceof Error
        ? cause.message
        : String(cause)
      if (hadDirtyChannel)
        channelError.value = detail
      if (hadDirtyRule || !hadDirtyChannel)
        ruleError.value = detail
    }
    finally {
      refreshBusy.value = false
    }
  }, triggerEl),
})

onBeforeUnmount(() => {
  unregisterDraft?.()
})

function startCreateChannel(event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  activeTab.value = 'channels'
  if (channelEditorOpen.value && !channel.value.id) {
    focusChannelFormHeading()
    return
  }
  if (!hasUnsavedChannel.value) {
    channelReturnOrigin = { kind: 'create' }
    applyResetChannel(true)
    channelEditorOpen.value = true
    focusChannelFormHeading()
    return
  }
  draftGuard.requestSwitch(
    'channel:__new__',
    '新增通知渠道',
    () => {
      channelReturnOrigin = { kind: 'create' }
      applyResetChannel(true)
      channelEditorOpen.value = true
    },
    triggerEl,
    focusChannelFormHeading,
  )
}

function editChannel(item: NotificationChannel, event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  activeTab.value = 'channels'
  if (channelEditorOpen.value && channel.value.id === item.id) {
    focusChannelFormHeading()
    return
  }
  if (!hasUnsavedChannel.value) {
    channelReturnOrigin = { kind: 'item', id: item.id }
    applyEditChannel(item)
    channelEditorOpen.value = true
    focusChannelFormHeading()
    return
  }
  draftGuard.requestSwitch(
    `channel:${item.id}`,
    `通知渠道「${item.name}」`,
    () => {
      channelReturnOrigin = { kind: 'item', id: item.id }
      applyEditChannel(item)
      channelEditorOpen.value = true
    },
    triggerEl,
    focusChannelFormHeading,
  )
}

function cancelChannelEdit(event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  if (!hasUnsavedChannel.value) {
    applyResetChannel(true)
    channelEditorOpen.value = false
    focusAfterChannelEditorClose()
    return
  }
  draftGuard.requestSwitch(
    'channel:__list__',
    '通知渠道列表',
    () => {
      applyResetChannel(true)
      channelEditorOpen.value = false
    },
    triggerEl,
    focusAfterChannelEditorClose,
  )
}

function startCreateRule(event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  activeTab.value = 'rules'
  if (ruleEditorOpen.value && !rule.value.id) {
    focusRuleFormHeading()
    return
  }
  if (!hasUnsavedRule.value) {
    ruleReturnOrigin = { kind: 'create' }
    applyResetRule(true)
    ruleEditorOpen.value = true
    focusRuleFormHeading()
    return
  }
  draftGuard.requestSwitch(
    'rule:__new__',
    '新增告警规则',
    () => {
      ruleReturnOrigin = { kind: 'create' }
      applyResetRule(true)
      ruleEditorOpen.value = true
    },
    triggerEl,
    focusRuleFormHeading,
  )
}

function editRule(item: AlertRule, event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  activeTab.value = 'rules'
  if (ruleEditorOpen.value && rule.value.id === item.id) {
    focusRuleFormHeading()
    return
  }
  if (!hasUnsavedRule.value) {
    ruleReturnOrigin = { kind: 'item', id: item.id }
    applyEditRule(item)
    ruleEditorOpen.value = true
    focusRuleFormHeading()
    return
  }
  draftGuard.requestSwitch(
    `rule:${item.id}`,
    `告警规则「${item.name}」`,
    () => {
      ruleReturnOrigin = { kind: 'item', id: item.id }
      applyEditRule(item)
      ruleEditorOpen.value = true
    },
    triggerEl,
    focusRuleFormHeading,
  )
}

function cancelRuleEdit(event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  if (!hasUnsavedRule.value) {
    applyResetRule(true)
    ruleEditorOpen.value = false
    focusAfterRuleEditorClose()
    return
  }
  draftGuard.requestSwitch(
    'rule:__list__',
    '告警规则列表',
    () => {
      applyResetRule(true)
      ruleEditorOpen.value = false
    },
    triggerEl,
    focusAfterRuleEditorClose,
  )
}

function handleRuleScopeModeUpdate(value: NodeScopeMode): void {
  ruleScopeMode.value = value
  ruleValidationError.value = ''
}

function handleRuleSelectedNodesUpdate(value: string[]): void {
  rule.value.node_ids = value
  ruleValidationError.value = ''
}

function handleRuleConfirmGlobalUpdate(value: boolean): void {
  confirmGlobalScope.value = value
  ruleValidationError.value = ''
}

function clearMissingChannels(): void {
  rule.value.channel_ids = pruneMissingChannels(rule.value.channel_ids, props.channels)
  ruleValidationError.value = ''
  ruleError.value = ''
}

function openRemove(item: PendingAlertRemoveTarget): void {
  if (busy.value)
    return
  if (deleteOutcome.value === 'failed' || deleteOutcome.value === 'saved')
    deleteAction.clearFeedback()
  removingTarget.value = { ...item }
}

function closeRemove(): void {
  if (busy.value)
    return
  removingTarget.value = null
  if (deleteOutcome.value === 'failed')
    deleteAction.clearFeedback()
}

function unlockUncertainDelete(key: string): void {
  if (!pendingDeleteLocks.value[key])
    return
  const next = { ...pendingDeleteLocks.value }
  delete next[key]
  pendingDeleteLocks.value = next
  if (deleteOutcome.value === 'uncertain')
    deleteAction.clearFeedback()
}

async function saveChannel(): Promise<void> {
  if (editingChannelMissing.value)
    return
  const wasExisting = Boolean(channel.value.id)
  if (!wasExisting && !pendingNewChannelId.value)
    pendingNewChannelId.value = createClientUuid()
  const targetId = wasExisting
    ? channel.value.id
    : pendingNewChannelId.value
  const payload = cloneNotificationChannel({
    ...channel.value,
    id: targetId,
  })
  const submittedRevision = channelEditRevision.value
  const urlChanged = payload.url !== channelBaseline.value.url
  const editorEl = channelEditorSectionRef.value
  const startedInsideEditor = isEditorFocusActive(editorEl)
  pendingUncertainChannelSave.value = null
  let closedChannelEditor = false
  const result = await channelAction.run(async () => {
    await getSharedApi().post('admin/channels', payload)
  }, {
    message: '已保存通知渠道',
    onCommitted: () => {
      applyResetChannel(false)
      channelEditorOpen.value = false
      closedChannelEditor = true
    },
  })
  if (closedChannelEditor && !channelEditorOpen.value) {
    if (shouldRestoreClosedEditorFocus(startedInsideEditor, editorEl, activeTab.value === 'channels'))
      focusAfterChannelEditorClose()
    else
      channelReturnOrigin = null
  }
  if (result === 'uncertain') {
    // Store minimal metadata only (never copy webhook URL / tokens into secondary state, shared locks, or alerts).
    pendingUncertainChannelSave.value = {
      targetId,
      wasExisting,
      name: payload.name,
      enabled: Boolean(payload.enabled),
      urlChanged,
      revision: submittedRevision,
      message: channelError.value,
      resyncError: '',
    }
  }
}

async function resyncChannel(event?: MouseEvent): Promise<void> {
  const pending = pendingUncertainChannelSave.value
  if (!pending) {
    await channelAction.resync('已重新同步最新状态')
    return
  }
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  const editorEl = channelEditorSectionRef.value
  const startedInsideEditor = isEditorFocusActive(editorEl, triggerEl)
  let closedChannelEditor = false
  pending.resyncError = ''
  const ok = await channelAction.resync({
    verify: () => {
      pendingUncertainChannelSave.value = null
      const fresh = props.channels.find(item => item.id === pending.targetId)
      if (!fresh) {
        return {
          resolved: true,
          message: pending.wasExisting
            ? `已核实：通知渠道「${pending.name}」已不存在`
            : `已同步最新状态：列表中尚未出现本次提交的新通知渠道「${pending.name}」，已保留当前输入与同一标识，请核对后再决定是否重新保存。`,
        }
      }
      const sameDraftContext = pending.wasExisting
        ? channel.value.id === pending.targetId
        : !channel.value.id && pendingNewChannelId.value === pending.targetId
      const editedAfterSubmit = sameDraftContext && channelEditRevision.value !== pending.revision
      const exactUneditedMatch = sameDraftContext
        && !editedAfterSubmit
        && !isChannelDraftDirty({
          ...channel.value,
          id: fresh.id,
        }, fresh)
      if (exactUneditedMatch) {
        if (pending.wasExisting) {
          applyEditChannel(fresh, false)
        }
        else {
          applyResetChannel(false)
          channelEditorOpen.value = false
          closedChannelEditor = true
        }
        return {
          resolved: true,
          message: pending.wasExisting
            ? `已核实：通知渠道「${pending.name}」的修改已在服务端生效`
            : `已核实：新通知渠道「${pending.name}」已在服务端创建`,
        }
      }
      const metaMatches = fresh.name === pending.name && Boolean(fresh.enabled) === pending.enabled
      if (sameDraftContext && !pending.wasExisting) {
        channel.value.id = fresh.id
        pendingNewChannelId.value = ''
        seenPendingNewChannelId.value = ''
        channelBaseline.value = cloneNotificationChannel(fresh)
      }
      else if (sameDraftContext && metaMatches && !pending.urlChanged) {
        channelBaseline.value = cloneNotificationChannel(fresh)
      }
      if (metaMatches && !pending.urlChanged && editedAfterSubmit) {
        return {
          resolved: true,
          message: pending.wasExisting
            ? `已核实：上次提交的通知渠道「${pending.name}」修改已在服务端生效；您之后的新修改已保留，尚未保存。`
            : `已核实：新通知渠道「${pending.name}」已创建；您之后的新修改已保留，尚未保存。`,
        }
      }
      return {
        resolved: true,
        message: `已同步最新状态：服务端已存在该标识对应的通知渠道「${pending.name}」，但当前表单包含未核实或更新后的修改（含 URL 变更），已保留当前输入，请核对后再决定是否重新保存。`,
      }
    },
  })
  if (closedChannelEditor && !channelEditorOpen.value) {
    if (shouldRestoreClosedEditorFocus(startedInsideEditor, editorEl, activeTab.value === 'channels'))
      focusAfterChannelEditorClose()
    else
      channelReturnOrigin = null
  }
  if (!ok && pendingUncertainChannelSave.value)
    pendingUncertainChannelSave.value.resyncError = channelResyncError.value
}

async function saveRule(): Promise<void> {
  if (editingRuleMissing.value)
    return
  ruleValidationError.value = ''
  const scopeError = validateScopedNodeSelection({
    guardGlobalScope: guardGlobalScope.value,
    scopeMode: ruleScopeMode.value,
    selectedIds: rule.value.node_ids,
    enabled: rule.value.enabled,
    confirmGlobalScope: confirmGlobalScope.value,
    nodes: props.nodes,
  })
  if (scopeError) {
    ruleValidationError.value = scopeError
    ruleSuccess.value = ''
    return
  }
  const channelValidationError = validateAlertDraftChannels(rule.value.channel_ids, props.channels)
  if (channelValidationError) {
    ruleValidationError.value = channelValidationError
    ruleSuccess.value = ''
    return
  }
  const wasExisting = Boolean(rule.value.id)
  if (!wasExisting && !pendingNewRuleId.value)
    pendingNewRuleId.value = createClientUuid()
  const targetId = wasExisting
    ? rule.value.id
    : pendingNewRuleId.value
  const submitted = cloneAlertRule({
    ...rule.value,
    id: targetId,
    node_ids: effectiveScopedNodeIds(ruleScopeMode.value, rule.value.node_ids),
  })
  const submittedRevision = ruleEditRevision.value
  const editorEl = ruleEditorSectionRef.value
  const startedInsideEditor = isEditorFocusActive(editorEl)
  pendingUncertainRuleSave.value = null
  let closedRuleEditor = false
  const result = await ruleAction.run(async () => {
    await getSharedApi().post('admin/alert-rules', submitted)
  }, {
    message: '已保存告警规则',
    onCommitted: () => {
      applyResetRule(false)
      ruleEditorOpen.value = false
      closedRuleEditor = true
    },
  })
  if (closedRuleEditor && !ruleEditorOpen.value) {
    if (shouldRestoreClosedEditorFocus(startedInsideEditor, editorEl, activeTab.value === 'rules'))
      focusAfterRuleEditorClose()
    else
      ruleReturnOrigin = null
  }
  if (result === 'uncertain') {
    if (shouldGuardGlobalScope(submitted)) {
      unverifiedScopedRuleTarget.value = {
        id: targetId,
        nodeIds: [...submitted.node_ids],
        enabled: Boolean(submitted.enabled),
      }
    }
    pendingUncertainRuleSave.value = {
      targetId,
      wasExisting,
      name: submitted.name,
      submitted,
      revision: submittedRevision,
      message: ruleError.value,
      resyncError: '',
    }
  }
}

async function resyncRule(event?: MouseEvent): Promise<void> {
  ruleValidationError.value = ''
  const pending = pendingUncertainRuleSave.value
  if (!pending) {
    await ruleAction.resync('已重新同步最新状态')
    return
  }
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  const editorEl = ruleEditorSectionRef.value
  const startedInsideEditor = isEditorFocusActive(editorEl, triggerEl)
  let closedRuleEditor = false
  pending.resyncError = ''
  const ok = await ruleAction.resync({
    verify: () => {
      pendingUncertainRuleSave.value = null
      const fresh = props.rules.find(item => item.id === pending.targetId)
      if (fresh && shouldGuardGlobalScope(fresh) && unverifiedScopedRuleTarget.value?.id === pending.targetId)
        unverifiedScopedRuleTarget.value = null
      if (!fresh) {
        return {
          resolved: true,
          message: pending.wasExisting
            ? `已核实：告警规则「${pending.name}」已不存在`
            : `已同步最新状态：列表中尚未出现新告警规则「${pending.name}」，已保留当前输入与同一标识，请核对后再决定是否重新保存。`,
        }
      }
      const applied = !isAlertRuleDraftDirty(pending.submitted, fresh, false)
      const sameDraftContext = pending.wasExisting
        ? rule.value.id === pending.targetId
        : !rule.value.id && pendingNewRuleId.value === pending.targetId
      const editedAfterSubmit = sameDraftContext && ruleEditRevision.value !== pending.revision
      if (applied) {
        if (sameDraftContext) {
          if (editedAfterSubmit) {
            if (!pending.wasExisting) {
              rule.value.id = fresh.id
              pendingNewRuleId.value = ''
              seenPendingNewRuleId.value = ''
            }
            ruleBaseline.value = cloneAlertRule(fresh)
          }
          else if (pending.wasExisting) {
            applyEditRule(fresh, false)
          }
          else {
            applyResetRule(false)
            ruleEditorOpen.value = false
            closedRuleEditor = true
          }
        }
        if (pending.wasExisting) {
          return {
            resolved: true,
            message: editedAfterSubmit
              ? `已核实：上次提交的告警规则「${pending.name}」修改已在服务端生效；您之后的新修改已保留，尚未保存。`
              : `已核实：告警规则「${pending.name}」的修改已在服务端生效`,
          }
        }
        return {
          resolved: true,
          message: editedAfterSubmit
            ? `已核实：新告警规则「${pending.name}」已创建；您之后的新修改已保留，尚未保存。`
            : `已核实：新告警规则「${pending.name}」已在服务端创建`,
        }
      }
      if (sameDraftContext && !pending.wasExisting) {
        rule.value.id = fresh.id
        pendingNewRuleId.value = ''
        seenPendingNewRuleId.value = ''
        ruleBaseline.value = cloneAlertRule(fresh)
      }
      return {
        resolved: true,
        message: `已同步最新状态：服务端告警规则「${pending.name}」与刚才提交不一致，已保留当前输入，请核对后再决定是否重新保存。`,
      }
    },
  })
  if (closedRuleEditor && !ruleEditorOpen.value) {
    if (shouldRestoreClosedEditorFocus(startedInsideEditor, editorEl, activeTab.value === 'rules'))
      focusAfterRuleEditorClose()
    else
      ruleReturnOrigin = null
  }
  if (!ok && pendingUncertainRuleSave.value)
    pendingUncertainRuleSave.value.resyncError = ruleResyncError.value
}

async function remove(): Promise<void> {
  if (!removingTarget.value || activeRemovingUncertain.value || removingTargetInvalidReason.value)
    return
  const sessionGen = getSessionGeneration()
  const item = { ...removingTarget.value }
  const key = `${item.kind}:${item.id}`
  const label = item.kind === 'channels'
    ? '通知渠道'
    : '告警规则'
  lastDeleteKind.value = item.kind
  let committedDelete = false
  const result = await deleteAction.run(async () => {
    await getSharedApi().post(`admin/${item.kind}/${encodeURIComponent(item.id)}/delete`)
  }, {
    message: `已删除${label}「${item.name}」`,
    riskyWrite: true,
    uncertainMessage: detail => `删除${label}「${item.name}」结果未确认（${detail}）。请先重新同步核对当前列表，勿直接重复提交。`,
    onCommitted: () => {
      if (!isSameActiveSession(sessionGen, auth.loggedIn))
        return
      removingTarget.value = null
      unlockUncertainDelete(key)
      committedDelete = true
    },
  })
  if (committedDelete && isSameActiveSession(sessionGen, auth.loggedIn)) {
    if (item.kind === 'channels') {
      if (effectiveChannelId.value === item.id) {
        applyResetChannel(false)
        channelEditorOpen.value = false
      }
      const ruleWasClean = !hasUnsavedRule.value
      rule.value.channel_ids = rule.value.channel_ids.filter(id => id !== item.id)
      if (ruleWasClean)
        ruleBaseline.value.channel_ids = ruleBaseline.value.channel_ids.filter(id => id !== item.id)
      emit('channelDeleted', item.id)
    }
    else {
      if (effectiveRuleId.value === item.id) {
        applyResetRule(false)
        ruleEditorOpen.value = false
      }
      emit('ruleDeleted', item.id)
    }
    return
  }
  if (result === 'uncertain') {
    setAlertConfigDeleteUncertainLock(sessionGen, auth.loggedIn, {
      key,
      kind: item.kind,
      id: item.id,
      name: item.name,
      message: deleteError.value,
      resyncError: '',
    })
  }
}

async function resyncDelete(entry?: PendingUncertainConfigDeleteLock<AlertConfigDeleteKind>): Promise<void> {
  if (!entry) {
    await deleteAction.resync('已重新同步最新状态')
    return
  }
  const sessionGen = getSessionGeneration()
  const targetWasDirtyBeforeResync = entry.kind === 'channels'
    ? effectiveChannelId.value === entry.id && hasUnsavedChannel.value
    : effectiveRuleId.value === entry.id && hasUnsavedRule.value
  entry.resyncError = ''
  const label = entry.kind === 'channels'
    ? '通知渠道'
    : '告警规则'
  lastDeleteKind.value = entry.kind
  let verifiedDeleted = false
  const ok = await deleteAction.resync({
    verify: () => {
      if (!isSameActiveSession(sessionGen, auth.loggedIn)) {
        return {
          resolved: false,
          error: '',
        }
      }
      unlockUncertainDelete(entry.key)
      const exists = entry.kind === 'channels'
        ? props.channels.some(item => item.id === entry.id)
        : props.rules.some(item => item.id === entry.id)
      if (!exists) {
        if (removingTarget.value?.kind === entry.kind && removingTarget.value.id === entry.id)
          removingTarget.value = null
        verifiedDeleted = true
        return {
          resolved: true,
          message: `已核实：${label}「${entry.name}」已删除`,
        }
      }
      return {
        resolved: true,
        message: `已核对最新状态：${label}「${entry.name}」仍存在，可确认后再决定是否重试删除。`,
      }
    },
  })
  if (verifiedDeleted && isSameActiveSession(sessionGen, auth.loggedIn)) {
    // Read-only resync must preserve dirty user edits (surfaced via editing*Missing) and block old UUID resurrection.
    if (entry.kind === 'channels') {
      if (effectiveChannelId.value === entry.id) {
        if (!targetWasDirtyBeforeResync && !hasUnsavedChannel.value) {
          applyResetChannel(false)
          channelEditorOpen.value = false
        }
        else {
          markPendingNewChannelRemoved(entry.id, entry.name)
        }
      }
    }
    else if (effectiveRuleId.value === entry.id) {
      if (!targetWasDirtyBeforeResync && !hasUnsavedRule.value) {
        applyResetRule(false)
        ruleEditorOpen.value = false
      }
      else {
        markPendingNewRuleRemoved(entry.id, entry.name)
      }
    }
    return
  }
  if (!ok && deleteResyncError.value && isSameActiveSession(sessionGen, auth.loggedIn) && pendingDeleteLocks.value[entry.key])
    pendingDeleteLocks.value[entry.key]!.resyncError = deleteResyncError.value
}
</script>

<template>
  <section aria-labelledby="alerts-title" class="space-y-4">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <h2 id="alerts-title" ref="sectionHeadingRef" tabindex="-1" class="text-lg font-semibold tracking-tight outline-none">
        通知与告警
      </h2>
      <div class="flex flex-wrap items-center gap-2">
        <Button v-if="activeTab === 'rules'" :ref="setCreateRuleButtonRef" type="button" class="min-h-11" :disabled="busy" @click="startCreateRule($event)">
          新增规则
        </Button>
        <Button v-else-if="activeTab === 'channels'" :ref="setCreateChannelButtonRef" type="button" class="min-h-11" :disabled="busy" @click="startCreateChannel($event)">
          新增渠道
        </Button>
      </div>
    </div>

    <div role="tablist" aria-label="通知与告警视图" class="flex flex-wrap items-center gap-x-5 gap-y-1 border-b border-border/80">
      <button
        v-for="(tab, index) in alertTabs"
        :id="`alerts-tab-${tab.id}`"
        :key="tab.id"
        type="button"
        role="tab"
        :aria-selected="activeTab === tab.id"
        :aria-controls="`alerts-panel-${tab.id}`"
        :tabindex="activeTab === tab.id ? 0 : -1"
        class="-mb-px inline-flex min-h-11 items-center gap-1.5 border-b-2 px-0.5 text-sm transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        :class="activeTab === tab.id
          ? 'border-emerald-700 font-semibold text-emerald-800 dark:border-emerald-400 dark:text-emerald-300'
          : 'border-transparent text-muted-foreground hover:text-foreground'"
        @click="activeTab = tab.id"
        @keydown="handleTabKeydown(index, $event)"
      >
        <span>{{ tab.label }}</span>
        <span class="rounded-full bg-muted px-1.5 py-0.5 text-xs font-medium text-muted-foreground">
          {{ tabCount(tab.id) }}
        </span>
        <span v-if="tabHasAttention(tab.id)" class="size-1.5 shrink-0 rounded-full bg-amber-500" aria-hidden="true" />
      </button>
    </div>

    <div
      v-show="activeTab === 'rules'"
      id="alerts-panel-rules"
      role="tabpanel"
      aria-labelledby="alerts-tab-rules"
      class="space-y-4"
    >
      <div v-if="showRuleDeleteRefreshAlert" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
        <p role="alert" class="text-sm text-destructive">
          {{ deleteError }}
        </p>
        <Button v-if="deleteNeedsResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncDelete()">
          重新同步
        </Button>
      </div>
      <div v-if="removingTarget === null && ruleDeleteLocks.length" class="space-y-2">
        <div v-for="entry in ruleDeleteLocks" :key="entry.key" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
          <p role="alert" class="text-sm text-destructive">
            {{ formatPendingAlert(entry.message, entry.resyncError) }}
          </p>
          <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncDelete(entry)">
            重新同步
          </Button>
        </div>
      </div>
      <p v-if="removingTarget === null && lastDeleteKind === 'alert-rules' && deleteSuccess" role="status" class="rounded-xl border border-border/80 bg-card px-3.5 py-2.5 text-sm text-success">
        {{ deleteSuccess }}
      </p>
      <div v-if="!ruleEditorOpen && (ruleAlert || showRuleResync)" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
        <p v-if="ruleAlert" role="alert" class="text-sm text-destructive">
          {{ ruleAlert }}
        </p>
        <Button v-if="showRuleResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncRule">
          重新同步
        </Button>
      </div>
      <p v-if="!ruleEditorOpen && ruleSuccess" role="status" class="rounded-xl border border-border/80 bg-card px-3.5 py-2.5 text-sm text-success">
        {{ ruleSuccess }}
      </p>

      <div class="overflow-hidden rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
        <p v-if="!rules.length" class="p-4 text-sm text-muted-foreground">
          尚无告警规则。点击右上角“新增规则”即可启用站内告警，通知渠道可按需配置。
        </p>
        <template v-else>
          <div
            aria-hidden="true"
            class="hidden border-b border-border/70 bg-muted/25 px-4 py-2.5 text-xs font-medium text-muted-foreground md:grid md:grid-cols-[minmax(0,2fr)_minmax(0,1.1fr)_minmax(0,1.2fr)_5.5rem_auto] md:items-center md:gap-3"
          >
            <span>告警规则</span>
            <span>监测范围</span>
            <span>通知去向</span>
            <span>状态</span>
            <span class="text-right">操作</span>
          </div>
          <ul aria-label="告警规则列表" class="divide-y divide-border/70">
            <li
              v-for="item in rules"
              :key="item.id"
              :data-editing="ruleEditorOpen && rule.id === item.id ? 'true' : undefined"
              class="flex flex-col gap-3 px-4 py-3.5 transition-colors md:grid md:grid-cols-[minmax(0,2fr)_minmax(0,1.1fr)_minmax(0,1.2fr)_5.5rem_auto] md:items-center md:gap-3"
              :class="ruleEditorOpen && rule.id === item.id ? 'bg-emerald-500/8 dark:bg-emerald-500/12' : ''"
            >
              <div class="min-w-0 space-y-1">
                <div class="flex flex-wrap items-center gap-1.5">
                  <p class="font-medium break-words">
                    {{ item.name }}
                  </p>
                  <Badge v-if="ruleEditorOpen && rule.id === item.id" variant="default">
                    正在编辑
                  </Badge>
                  <Badge v-if="ruleEditorOpen && rule.id === item.id && hasUnsavedRule" variant="outline">
                    未保存
                  </Badge>
                </div>
                <p class="text-xs text-muted-foreground">
                  {{ formatRuleCondition(item) }}
                </p>
              </div>

              <div class="flex flex-wrap items-center gap-1.5 text-xs">
                <span class="text-foreground">{{ ruleScopeSummary(item).label }}</span>
                <Badge v-if="ruleScopeSummary(item).warningLabel" variant="destructive">
                  {{ ruleScopeSummary(item).warningLabel }}
                </Badge>
              </div>

              <div class="flex flex-wrap items-center gap-1.5 text-xs">
                <span class="text-foreground">{{ ruleChannelSummary(item).label }}</span>
                <Badge v-if="ruleChannelSummary(item).warningLabel" :variant="ruleChannelSummary(item).missingCount > 0 ? 'destructive' : 'secondary'">
                  {{ ruleChannelSummary(item).warningLabel }}
                </Badge>
              </div>

              <span class="inline-flex items-center gap-1.5 text-xs font-medium">
                <span
                  class="size-2 shrink-0 rounded-full"
                  :class="item.enabled ? 'bg-emerald-600 dark:bg-emerald-400' : 'bg-muted-foreground/50'"
                  aria-hidden="true"
                />
                <span :class="item.enabled ? 'text-emerald-800 dark:text-emerald-300' : 'text-muted-foreground'">
                  {{ item.enabled ? '已启用' : '已停用' }}
                </span>
              </span>

              <div class="flex flex-wrap items-center justify-end gap-2">
                <Button :ref="el => setRuleEditButtonRef(item.id, el)" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="editRule(item, $event)">
                  编辑
                </Button>
                <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="openRemove({ kind: 'alert-rules', id: item.id, name: item.name })">
                  删除
                </Button>
              </div>
            </li>
          </ul>
        </template>
      </div>

      <p class="text-xs leading-relaxed text-muted-foreground">
        切换页签保留规则与渠道各自的未保存草稿；Webhook 渠道默认关闭，启用后仅发送节点名、ID 与状态摘要，不含 IP 或凭据。流量告警使用每个节点的本地周期流量统计，无数据或未设额度时暂停判定，不将缺数据当作恢复。
      </p>

      <section v-if="ruleEditorOpen" ref="ruleEditorSectionRef" class="space-y-4 rounded-xl border border-border/80 bg-card p-4 text-card-foreground shadow-2xs">
        <div class="flex flex-wrap items-center gap-2 border-b border-border/70 pb-3">
          <Button
            type="button"
            variant="ghost"
            class="-ml-2 min-h-10 px-2 text-emerald-800 hover:text-emerald-900 dark:text-emerald-300 dark:hover:text-emerald-200"
            :disabled="busy"
            @click="cancelRuleEdit($event)"
          >
            <Icon icon="lucide:arrow-left" class="size-4" aria-hidden="true" />
            返回告警规则
          </Button>
          <h3 ref="ruleFormHeadingRef" tabindex="-1" class="text-base font-semibold outline-none">
            {{ rule.id ? '编辑规则' : '新增规则' }}
          </h3>
          <Badge v-if="rule.id && (ruleBaseline.name || removedRuleName)" variant="secondary">
            {{ ruleBaseline.name || removedRuleName }}
          </Badge>
          <Badge v-if="hasUnsavedRule" variant="outline">
            未保存
          </Badge>
        </div>

        <p v-if="editingRuleMissing" role="alert" class="rounded-lg border border-destructive/40 p-3 text-sm text-destructive">
          当前正在编辑的告警规则「{{ ruleBaseline.name || removedRuleName || rule.id }}」在最新同步中已不存在，无法继续保存。当前未保存输入仍保留在表单中，请点击“取消编辑”返回列表。
        </p>
        <p v-else-if="hasUnsavedRule" role="status" class="flex items-center gap-2 text-sm text-amber-800 dark:text-amber-300">
          <span class="size-2 shrink-0 rounded-full bg-amber-500" aria-hidden="true" />
          告警规则表单有未保存修改；仅在切换告警规则、离开栏目或主动刷新时提示，不会影响通知渠道草稿。
        </p>

        <form class="space-y-4" :aria-busy="busy" @submit.prevent="saveRule">
          <fieldset :disabled="busy" class="m-0 grid gap-4 border-0 p-0 sm:grid-cols-2 lg:grid-cols-3">
            <legend class="sr-only">
              告警规则参数
            </legend>
            <label class="grid gap-1.5 text-sm">规则名称<Input v-model="rule.name" class="h-11" required maxlength="128" /></label>
            <label class="grid gap-1.5 text-sm">监测条件<SelectControl v-model="rule.metric" aria-label="监测条件" :disabled="busy" :options="metricOptions" /></label>
            <label v-if="rule.metric !== 'offline'" class="grid gap-1.5 text-sm">{{ thresholdLabel }}<Input v-model="rule.threshold" class="h-11" type="number" min="0" :max="rule.metric === 'expiry' ? 3650 : 100" step="any" required /></label>
            <label class="grid gap-1.5 text-sm">持续时间（秒）<Input v-model="rule.duration_seconds" class="h-11" type="number" min="0" max="86400" required /></label>
            <label class="grid gap-1.5 text-sm">通知冷却（秒）<Input v-model="rule.cooldown_seconds" class="h-11" type="number" min="60" max="604800" required /></label>
            <label class="flex min-h-11 items-center gap-2 self-end text-sm"><input v-model="rule.enabled" type="checkbox" class="size-4 accent-primary">启用规则</label>
          </fieldset>
          <div class="grid gap-4 md:grid-cols-2">
            <AdminNodeScopeSelector
              id-prefix="alert-rule-nodes"
              legend="监测节点"
              :nodes="props.nodes"
              :options="assignableNodes"
              :scope-mode="ruleScopeMode"
              :selected-ids="rule.node_ids"
              :disabled="busy"
              :needs-global-confirmation="needsGlobalConfirmation"
              :confirm-global-scope="confirmGlobalScope"
              global-confirm-warning="当前规则将应用于所有活动节点（含之后注册）且处于启用状态。为避免静默扩大告警范围，请选择活动节点、保持停用，或显式确认改为应用于所有活动节点。"
              :reset-nonce="ruleSelectorResetNonce"
              compact
              @update:scope-mode="handleRuleScopeModeUpdate"
              @update:selected-ids="handleRuleSelectedNodesUpdate"
              @update:confirm-global-scope="handleRuleConfirmGlobalUpdate"
            />
            <fieldset :disabled="busy" class="m-0 space-y-2 rounded-xl border border-border/80 bg-muted/15 p-3.5">
              <legend class="sr-only">
                通知渠道（可选）
              </legend>
              <p class="text-sm font-medium text-foreground">
                通知渠道（可选）
              </p>
              <p class="text-xs text-muted-foreground">
                不选择渠道时，仅记录站内告警事件。
              </p>
              <div v-if="selectableChannels.length" class="max-h-64 space-y-2 overflow-auto">
                <label v-for="item in selectableChannels" :key="item.id" class="flex min-h-9 items-center gap-2 text-sm" :class="item.missing ? 'text-destructive' : ''">
                  <input v-model="rule.channel_ids" type="checkbox" :value="item.id" class="size-4 accent-primary">
                  {{ item.label }}
                </label>
              </div>
              <p v-else class="py-2 text-xs text-muted-foreground">
                暂无已配置的通知渠道，可在「通知渠道」页签中新增。
              </p>
              <div v-if="hasMissingChannels" class="mt-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-destructive/40 p-2.5 text-xs">
                <span class="text-destructive">草稿包含已失效渠道，请取消勾选或移除后再保存。</span>
                <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="clearMissingChannels">
                  移除失效渠道
                </Button>
              </div>
            </fieldset>
          </div>
          <div class="space-y-2 border-t border-border/70 pt-3.5">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="cancelRuleEdit($event)">
                取消编辑
              </Button>
              <div class="flex flex-wrap items-center gap-2">
                <span v-if="needsGlobalConfirmation && !confirmGlobalScope" class="text-xs text-amber-800 dark:text-amber-300">
                  请先勾选上方范围扩大确认
                </span>
                <Button v-if="showRuleResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncRule($event)">
                  重新同步
                </Button>
                <Button type="submit" class="min-h-11" :disabled="busy || editingRuleMissing || (needsGlobalConfirmation && !confirmGlobalScope)">
                  {{ ruleBusy ? '正在保存…' : '保存规则' }}
                </Button>
              </div>
            </div>
            <p v-if="ruleValidationError" role="alert" class="text-sm text-destructive">
              {{ ruleValidationError }}
            </p>
            <p v-if="ruleAlert" role="alert" class="text-sm text-destructive">
              {{ ruleAlert }}
            </p>
            <p v-if="ruleSuccess" role="status" class="text-sm text-success">
              {{ ruleSuccess }}
            </p>
          </div>
        </form>
      </section>
    </div>

    <div
      v-show="activeTab === 'channels'"
      id="alerts-panel-channels"
      role="tabpanel"
      aria-labelledby="alerts-tab-channels"
      class="space-y-4"
    >
      <p class="text-sm text-muted-foreground">
        渠道默认关闭。显式启用后向配置的 HTTPS 地址发送节点名称与 ID、规则、状态、时间及简短原因；不发送 IP、凭据或原始指标快照。请妥善保管 URL 中的令牌。
      </p>
      <div v-if="showChannelDeleteRefreshAlert" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
        <p role="alert" class="text-sm text-destructive">
          {{ deleteError }}
        </p>
        <Button v-if="deleteNeedsResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncDelete()">
          重新同步
        </Button>
      </div>
      <div v-if="removingTarget === null && channelDeleteLocks.length" class="space-y-2">
        <div v-for="entry in channelDeleteLocks" :key="entry.key" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
          <p role="alert" class="text-sm text-destructive">
            {{ formatPendingAlert(entry.message, entry.resyncError) }}
          </p>
          <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncDelete(entry)">
            重新同步
          </Button>
        </div>
      </div>
      <p v-if="removingTarget === null && lastDeleteKind === 'channels' && deleteSuccess" role="status" class="rounded-xl border border-border/80 bg-card px-3.5 py-2.5 text-sm text-success">
        {{ deleteSuccess }}
      </p>
      <div v-if="!channelEditorOpen && (channelAlert || showChannelResync)" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
        <p v-if="channelAlert" role="alert" class="text-sm text-destructive">
          {{ channelAlert }}
        </p>
        <Button v-if="showChannelResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncChannel">
          重新同步
        </Button>
      </div>
      <p v-if="!channelEditorOpen && channelSuccess" role="status" class="rounded-xl border border-border/80 bg-card px-3.5 py-2.5 text-sm text-success">
        {{ channelSuccess }}
      </p>

      <div class="overflow-hidden rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
        <p v-if="!channels.length" class="p-4 text-sm text-muted-foreground">
          尚无通知渠道。点击右上角“新增渠道”配置 Webhook，渠道默认保持关闭。
        </p>
        <ul v-else aria-label="通知渠道列表" class="divide-y divide-border/70">
          <li
            v-for="item in channels"
            :key="item.id"
            :data-editing="channelEditorOpen && channel.id === item.id ? 'true' : undefined"
            class="flex flex-wrap items-center justify-between gap-3 px-4 py-3.5 transition-colors"
            :class="channelEditorOpen && channel.id === item.id ? 'bg-emerald-500/8 dark:bg-emerald-500/12' : ''"
          >
            <div class="flex min-w-0 flex-wrap items-center gap-2">
              <p class="font-medium break-words">
                {{ item.name }}
              </p>
              <span class="inline-flex items-center gap-1.5 text-xs font-medium">
                <span
                  class="size-2 shrink-0 rounded-full"
                  :class="item.enabled ? 'bg-emerald-600 dark:bg-emerald-400' : 'bg-muted-foreground/50'"
                  aria-hidden="true"
                />
                <span :class="item.enabled ? 'text-emerald-800 dark:text-emerald-300' : 'text-muted-foreground'">
                  {{ item.enabled ? '已启用' : '已停用' }}
                </span>
              </span>
              <Badge v-if="channelEditorOpen && channel.id === item.id" variant="default">
                正在编辑
              </Badge>
              <Badge v-if="channelEditorOpen && channel.id === item.id && hasUnsavedChannel" variant="outline">
                未保存
              </Badge>
            </div>
            <div class="flex flex-wrap items-center gap-2">
              <Button :ref="el => setChannelEditButtonRef(item.id, el)" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="editChannel(item, $event)">
                编辑
              </Button>
              <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="openRemove({ kind: 'channels', id: item.id, name: item.name })">
                删除
              </Button>
            </div>
          </li>
        </ul>
      </div>

      <section v-if="channelEditorOpen" ref="channelEditorSectionRef" class="space-y-4 rounded-xl border border-border/80 bg-card p-4 text-card-foreground shadow-2xs">
        <div class="flex flex-wrap items-center gap-2 border-b border-border/70 pb-3">
          <Button
            type="button"
            variant="ghost"
            class="-ml-2 min-h-10 px-2 text-emerald-800 hover:text-emerald-900 dark:text-emerald-300 dark:hover:text-emerald-200"
            :disabled="busy"
            @click="cancelChannelEdit($event)"
          >
            <Icon icon="lucide:arrow-left" class="size-4" aria-hidden="true" />
            返回通知渠道
          </Button>
          <h3 ref="channelFormHeadingRef" tabindex="-1" class="text-base font-semibold outline-none">
            {{ channel.id ? '编辑渠道' : '新增渠道' }}
          </h3>
          <Badge v-if="channel.id && (channelBaseline.name || removedChannelName)" variant="secondary">
            {{ channelBaseline.name || removedChannelName }}
          </Badge>
          <Badge v-if="hasUnsavedChannel" variant="outline">
            未保存
          </Badge>
        </div>

        <p v-if="editingChannelMissing" role="alert" class="rounded-lg border border-destructive/40 p-3 text-sm text-destructive">
          当前正在编辑的通知渠道「{{ channelBaseline.name || removedChannelName || channel.id }}」在最新同步中已不存在，无法继续保存。当前未保存输入仍保留在表单中，请点击“取消编辑”返回列表。
        </p>
        <p v-else-if="hasUnsavedChannel" role="status" class="flex items-center gap-2 text-sm text-amber-800 dark:text-amber-300">
          <span class="size-2 shrink-0 rounded-full bg-amber-500" aria-hidden="true" />
          通知渠道表单有未保存修改；仅在切换通知渠道、离开栏目或主动刷新时提示，不会影响告警规则草稿。
        </p>

        <form class="space-y-4" :aria-busy="busy" @submit.prevent="saveChannel">
          <fieldset :disabled="busy" class="m-0 grid gap-4 border-0 p-0 sm:grid-cols-2">
            <legend class="sr-only">
              Webhook 通知渠道参数
            </legend>
            <label class="grid gap-1.5 text-sm">渠道名称<Input v-model="channel.name" class="h-11" required maxlength="128" /></label>
            <label class="grid gap-1.5 text-sm">Webhook URL<Input v-model="channel.url" class="h-11" type="url" pattern="https://.*" autocomplete="off" required maxlength="2048" placeholder="https://" /></label>
            <label class="flex min-h-11 items-center gap-2 text-sm sm:col-span-2"><input v-model="channel.enabled" type="checkbox" class="size-4 accent-primary">启用渠道并允许发送上述告警信息</label>
          </fieldset>
          <div class="space-y-2 border-t border-border/70 pt-3.5">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="cancelChannelEdit($event)">
                取消编辑
              </Button>
              <div class="flex flex-wrap items-center gap-2">
                <Button v-if="showChannelResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncChannel($event)">
                  重新同步
                </Button>
                <Button type="submit" class="min-h-11" :disabled="busy || editingChannelMissing">
                  {{ channelBusy ? '正在保存…' : '保存渠道' }}
                </Button>
              </div>
            </div>
            <p v-if="channelAlert" role="alert" class="text-sm text-destructive">
              {{ channelAlert }}
            </p>
            <p v-if="channelSuccess" role="status" class="text-sm text-success">
              {{ channelSuccess }}
            </p>
          </div>
        </form>
      </section>
    </div>

    <div
      v-show="activeTab === 'incidents'"
      id="alerts-panel-incidents"
      role="tabpanel"
      aria-labelledby="alerts-tab-incidents"
      class="space-y-4"
    >
      <div class="overflow-hidden rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
        <div class="border-b border-border/70 px-4 py-3">
          <h3 class="text-sm font-semibold">
            告警事件
          </h3>
        </div>
        <p v-if="!incidents.length" class="p-4 text-sm text-muted-foreground">
          尚无告警事件。
        </p>
        <div v-else class="max-h-[32rem] overflow-auto">
          <table class="w-full text-left text-sm">
            <caption class="sr-only">
              最近告警事件
            </caption>
            <thead>
              <tr class="border-b border-border/70 bg-muted/25 text-xs text-muted-foreground">
                <th class="px-4 py-2.5 font-medium">
                  节点
                </th>
                <th class="px-4 py-2.5 font-medium">
                  状态
                </th>
                <th class="px-4 py-2.5 font-medium">
                  说明
                </th>
                <th class="px-4 py-2.5 font-medium">
                  更新时间
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border/70">
              <tr v-for="incident in incidents" :key="incident.id">
                <th class="px-4 py-3 font-medium">
                  {{ nodeName(incident.node_id) }}
                  <p v-if="rules.some(item => item.id === incident.rule_id && item.metric === 'traffic')" class="mt-1 max-w-xs text-xs font-normal text-muted-foreground">
                    {{ trafficSelectionDetails(nodes.find(item => item.id === incident.node_id)?.selected_traffic) }}
                    <span v-if="nodes.find(item => item.id === incident.node_id)?.selected_traffic?.percentage == null"> · 当前不可判定，保留既有事件状态</span>
                  </p>
                </th>
                <td class="px-4 py-3">
                  {{ incidentStatus(incident.status) }}
                </td>
                <td class="px-4 py-3">
                  {{ incident.message }}
                </td>
                <td class="whitespace-nowrap px-4 py-3 text-muted-foreground">
                  {{ date(incident.updated_at_unix_ms) }}
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>

      <div v-if="failures.length" class="overflow-hidden rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
        <div class="border-b border-border/70 px-4 py-3">
          <h3 class="text-sm font-semibold">
            最近通知投递失败
          </h3>
        </div>
        <ul class="max-h-64 divide-y divide-border/70 overflow-auto text-sm">
          <li v-for="(failure, index) in failures" :key="index" class="px-4 py-2.5">
            <span class="text-muted-foreground">{{ date(failure.happened_at_unix_ms) }}</span> · {{ failure.subject }}
          </li>
        </ul>
      </div>
    </div>

    <Dialog :open="draftGuardOpen" @update:open="value => { if (!value) cancelDraftGuard() }">
      <DialogContent @close-auto-focus="restoreDraftGuardFocus">
        <DialogHeader>
          <DialogTitle>放弃未保存修改？</DialogTitle>
          <DialogDescription>{{ draftGuardDescription }}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" class="min-h-11" @click="cancelDraftGuard">
            取消，继续编辑
          </Button>
          <Button variant="destructive" class="min-h-11" @click="confirmDraftGuard">
            {{ draftGuardConfirmLabel }}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>

    <Dialog :open="removingTarget !== null" @update:open="value => { if (!value) closeRemove() }">
      <DialogContent :show-close="!busy" @escape-key-down="event => { if (busy) event.preventDefault() }" @interact-outside="event => { if (busy) event.preventDefault() }">
        <DialogHeader>
          <DialogTitle>{{ removingDialogTitle }}</DialogTitle>
          <DialogDescription>确认删除“{{ removingTarget?.name }}”？此操作会影响后续告警通知。</DialogDescription>
        </DialogHeader>
        <p v-if="removingDraftWarning" class="text-sm text-muted-foreground">
          {{ removingDraftWarning }}
        </p>
        <p v-if="removingTargetInvalidReason" role="alert" class="text-sm text-destructive">
          {{ removingTargetInvalidReason }}
        </p>
        <p v-else-if="activeRemovingUncertain" role="alert" class="text-sm text-destructive">
          {{ formatPendingAlert(activeRemovingUncertain.message, activeRemovingUncertain.resyncError) }}
        </p>
        <p v-else-if="removingTarget && deleteError" role="alert" class="text-sm text-destructive">
          {{ deleteError }}
        </p>
        <p v-if="removingTarget && !removingTargetInvalidReason && !activeRemovingUncertain && deleteSuccess" role="status" class="text-sm text-success">
          {{ deleteSuccess }}
        </p>
        <DialogFooter>
          <Button variant="outline" class="min-h-11" :disabled="busy" @click="closeRemove">
            取消
          </Button>
          <Button v-if="activeRemovingUncertain && !removingTargetInvalidReason" variant="outline" class="min-h-11" :disabled="busy" @click="resyncDelete(activeRemovingUncertain)">
            重新同步
          </Button>
          <Button variant="destructive" class="min-h-11" :disabled="busy || Boolean(activeRemovingUncertain) || Boolean(removingTargetInvalidReason)" @click="remove">
            {{ removingConfirmLabel }}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </section>
</template>
