<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue'
import type { RouteLocationNormalized } from 'vue-router'
import type { ManagedNode, ProbeTask } from '@/utils/admin'
import type { NodeScopeMode, NodeTargetScopeSummary } from '@/utils/adminEditing'
import type { PendingUncertainConfigDeleteLock } from '@/utils/adminUncertain'
import { Icon } from '@iconify/vue'
import { computed, inject, nextTick, onBeforeUnmount, ref, watch } from 'vue'
import AdminNodeScopeSelector from '@/components/admin/AdminNodeScopeSelector.vue'
import ProbeHistory from '@/components/ProbeHistory.vue'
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
  cloneProbeTask,
  createClientUuid,
  effectiveScopedNodeIds,
  focusAndRevealElement,
  initialNodeScopeMode,
  isEditorFocusActive,
  isProbeDraftDirty,
  requiresGlobalScopeConfirmation,
  scrollAndFocusHeading,
  shouldGuardGlobalScope,
  shouldRestoreClosedEditorFocus,
  summarizeNodeTargetScope,
  validateScopedNodeSelection,
} from '@/utils/adminEditing'
import {
  isSameActiveSession,
  probeDeleteUncertainLocks,
  setProbeDeleteUncertainLock,
} from '@/utils/adminUncertain'
import { ApiError, getSharedApi } from '@/utils/api'
import { getSessionGeneration } from '@/utils/session'

interface PendingUncertainProbeSave {
  targetId: string
  wasExisting: boolean
  name: string
  submitted: ProbeTask
  revision: number
  message: string
  resyncError: string
}

interface PendingProbeRemoveTarget {
  id: string
  name: string
}

type ProbeEditorFocusOrigin = { kind: 'create' } | { kind: 'task', id: string }

const props = defineProps<{ probes: ProbeTask[], nodes: ManagedNode[], refresh: () => Promise<void> }>()
const emit = defineEmits<{ probeDeleted: [id: string] }>()
const auth = useAuthStore()
const draftRegistry = inject(ADMIN_DRAFT_REGISTRY_KEY, null)

function blank(): ProbeTask {
  return {
    id: '',
    name: '',
    weight: 0,
    kind: 'icmp',
    target: '',
    interval_seconds: 60,
    timeout_seconds: 5,
    enabled: true,
    node_ids: [],
  }
}

const draft = ref<ProbeTask>(blank())
const baseline = ref<ProbeTask>(blank())
const editorOpen = ref(false)
const showHistory = ref(false)
const scopeMode = ref<NodeScopeMode>('scoped')
const selectorResetNonce = ref(0)
const pendingCreateId = ref('')
const seenPendingCreateId = ref('')
const removedTaskName = ref('')
const unverifiedScopedTarget = ref<{ id: string, nodeIds: string[], enabled: boolean } | null>(null)
const confirmGlobalScope = ref(false)
const editRevision = ref(0)
const refreshBusy = ref(false)
const removingTarget = ref<PendingProbeRemoveTarget | null>(null)
const sectionHeadingRef = ref<HTMLElement | null>(null)
const createTaskButtonRef = ref<HTMLElement | null>(null)
const editorSectionRef = ref<HTMLElement | null>(null)
const formHeadingRef = ref<HTMLElement | null>(null)
const taskEditButtonEls = new Map<string, HTMLElement>()
let editorReturnOrigin: ProbeEditorFocusOrigin | null = null
const pendingUncertainSave = ref<PendingUncertainProbeSave | null>(null)
const saveValidationError = ref('')
const pendingDeleteLocks = probeDeleteUncertainLocks

const saveAction = useAdminAction(props.refresh)
const deleteAction = useAdminAction(props.refresh)

const {
  busy: saveBusy,
  error: saveError,
  resyncError: saveResyncError,
  success: saveSuccess,
  needsResync: saveNeedsResync,
} = saveAction
const {
  busy: deleteBusy,
  error: deleteError,
  resyncError: deleteResyncError,
  success: deleteSuccess,
  outcome: deleteOutcome,
  needsResync: deleteNeedsResync,
} = deleteAction

const busy = computed(() => saveBusy.value || deleteBusy.value || refreshBusy.value)
const baselineScopeMode = computed(() => initialNodeScopeMode(baseline.value))
const hasUnsavedChanges = computed(() => isProbeDraftDirty(
  draft.value,
  baseline.value,
  confirmGlobalScope.value,
  scopeMode.value,
  baselineScopeMode.value,
))
const effectiveEditingId = computed(() => draft.value.id || pendingCreateId.value)
const liveEditingTask = computed(() => effectiveEditingId.value
  ? props.probes.find(task => task.id === effectiveEditingId.value)
  : undefined)
const editingTaskMissing = computed(() => Boolean(draft.value.id) && !props.probes.some(task => task.id === draft.value.id))

// Combine latest GET snapshot with any still-unverified scoped submission for the same ID so neither stale GET nor 400 retries can bypass #312.
const matchingUnverifiedScope = computed(() => {
  const pending = unverifiedScopedTarget.value
  if (!pending || !effectiveEditingId.value || pending.id !== effectiveEditingId.value)
    return null
  return pending
})
const persistedBaseScope = computed(() => {
  if (liveEditingTask.value)
    return liveEditingTask.value
  if (draft.value.id)
    return baseline.value
  return undefined
})
const persistedNodeIds = computed(() => {
  const ids = new Set<string>()
  if (persistedBaseScope.value) {
    for (const id of persistedBaseScope.value.node_ids)
      ids.add(id)
  }
  if (matchingUnverifiedScope.value) {
    for (const id of matchingUnverifiedScope.value.nodeIds)
      ids.add(id)
  }
  return Array.from(ids)
})
const guardGlobalScope = computed(() => {
  if (persistedBaseScope.value && shouldGuardGlobalScope(persistedBaseScope.value))
    return true
  if (matchingUnverifiedScope.value)
    return true
  return false
})
const persistedScopeSignature = computed(() => {
  const basePart = persistedBaseScope.value
    ? `${persistedBaseScope.value.id}|${persistedBaseScope.value.enabled ? '1' : '0'}|${[...persistedBaseScope.value.node_ids].sort().join(',')}`
    : ''
  const unverifiedPart = matchingUnverifiedScope.value
    ? `${matchingUnverifiedScope.value.id}|${matchingUnverifiedScope.value.enabled ? '1' : '0'}|${[...matchingUnverifiedScope.value.nodeIds].sort().join(',')}`
    : ''
  return `${basePart}::${unverifiedPart}`
})

const visibleNodes = computed(() => props.nodes.filter(node => !node.hidden && !node.disabled))
const assignableNodes = computed(() => buildAssignableNodes(props.nodes, draft.value.node_ids, persistedNodeIds.value))
const needsGlobalConfirmation = computed(() => requiresGlobalScopeConfirmation(
  guardGlobalScope.value,
  scopeMode.value,
  draft.value.enabled,
))
const resultNode = ref(visibleNodes.value[0]?.id ?? '')

const activeDeleteLocks = computed(() => Object.values(pendingDeleteLocks.value))
const activeRemovingUncertain = computed(() => {
  const target = removingTarget.value
  if (!target)
    return null
  return pendingDeleteLocks.value[`probes:${target.id}`] ?? null
})
const removingTargetInvalidReason = computed(() => {
  const target = removingTarget.value
  if (!target)
    return ''
  if (!props.probes.some(task => task.id === target.id))
    return `探测任务「${target.name}」在最新同步中已不存在，本次确认已失效，无法执行。`
  return ''
})
const removingDiscardsActiveDraft = computed(() => Boolean(
  removingTarget.value
  && effectiveEditingId.value === removingTarget.value.id
  && hasUnsavedChanges.value,
))
const saveAlert = computed(() => {
  const pending = pendingUncertainSave.value
  if (pending) {
    return pending.resyncError
      ? `${pending.message}（重新同步失败：${pending.resyncError}）`
      : pending.message
  }
  return saveError.value
})
const showSaveResync = computed(() => saveNeedsResync.value || Boolean(pendingUncertainSave.value))
const showListDeleteRefreshAlert = computed(() => removingTarget.value === null && deleteOutcome.value === 'refresh_failed' && Boolean(deleteError.value))
const targetPlaceholder = computed(() => {
  if (draft.value.kind === 'http')
    return 'https://example.com'
  if (draft.value.kind === 'tcp')
    return 'example.com:443'
  return 'example.com'
})

function formatPendingAlert(message: string, resyncFailure: string): string {
  return resyncFailure
    ? `${message}（重新同步失败：${resyncFailure}）`
    : message
}

function scopeSummary(task: ProbeTask): NodeTargetScopeSummary {
  return summarizeNodeTargetScope(task.node_ids, props.nodes)
}

function resolveElement(el: Element | ComponentPublicInstance | null): HTMLElement | null {
  if (el instanceof HTMLElement)
    return el
  if (el && '$el' in el && el.$el instanceof HTMLElement)
    return el.$el
  return null
}

function setCreateTaskButtonRef(el: Element | ComponentPublicInstance | null): void {
  createTaskButtonRef.value = resolveElement(el)
}

function setTaskEditButtonRef(id: string, el: Element | ComponentPublicInstance | null): void {
  const resolved = resolveElement(el)
  if (resolved)
    taskEditButtonEls.set(id, resolved)
  else
    taskEditButtonEls.delete(id)
}

function focusFormHeading(): void {
  void nextTick(() => scrollAndFocusHeading(formHeadingRef.value))
}

function focusAfterEditorClose(): void {
  const origin = editorReturnOrigin
  editorReturnOrigin = null
  void nextTick(() => {
    let candidate: HTMLElement | null = null
    if (origin?.kind === 'task')
      candidate = taskEditButtonEls.get(origin.id) ?? null
    else if (origin?.kind === 'create')
      candidate = createTaskButtonRef.value
    if (candidate?.isConnected && !(candidate instanceof HTMLButtonElement && candidate.disabled)) {
      focusAndRevealElement(candidate)
      return
    }
    if (createTaskButtonRef.value?.isConnected && !(createTaskButtonRef.value instanceof HTMLButtonElement && createTaskButtonRef.value.disabled)) {
      focusAndRevealElement(createTaskButtonRef.value)
      return
    }
    focusAndRevealElement(sectionHeadingRef.value)
  })
}

function applyResetDraft(clearFeedback = true): void {
  draft.value = blank()
  baseline.value = blank()
  scopeMode.value = 'scoped'
  selectorResetNonce.value++
  pendingCreateId.value = ''
  seenPendingCreateId.value = ''
  removedTaskName.value = ''
  unverifiedScopedTarget.value = null
  confirmGlobalScope.value = false
  pendingUncertainSave.value = null
  saveValidationError.value = ''
  if (clearFeedback)
    saveAction.clearFeedback()
}

function applyEditTask(task: ProbeTask, clearFeedback = true): void {
  draft.value = cloneProbeTask(task)
  baseline.value = cloneProbeTask(task)
  scopeMode.value = initialNodeScopeMode(task)
  selectorResetNonce.value++
  pendingCreateId.value = ''
  seenPendingCreateId.value = ''
  removedTaskName.value = ''
  unverifiedScopedTarget.value = null
  confirmGlobalScope.value = false
  pendingUncertainSave.value = null
  saveValidationError.value = ''
  if (clearFeedback)
    saveAction.clearFeedback()
}

function markPendingCreateRemoved(removedId: string, displayName: string): void {
  if (!draft.value.id && pendingCreateId.value === removedId) {
    draft.value.id = removedId
    removedTaskName.value = displayName
    pendingCreateId.value = ''
    seenPendingCreateId.value = ''
    unverifiedScopedTarget.value = null
    pendingUncertainSave.value = null
  }
}

watch(visibleNodes, (nodes) => {
  if (!nodes.some(node => node.id === resultNode.value))
    resultNode.value = nodes[0]?.id ?? ''
})

watch(scopeMode, (mode) => {
  if (mode !== 'all')
    confirmGlobalScope.value = false
})

watch(persistedScopeSignature, (next, prev) => {
  if (next !== prev)
    confirmGlobalScope.value = false
})

watch(
  [
    draft,
    scopeMode,
    confirmGlobalScope,
  ],
  () => {
    if (!refreshBusy.value)
      editRevision.value++
  },
  { deep: true, flush: 'sync' },
)

watch(
  () => props.probes,
  (probes) => {
    if (!draft.value.id) {
      if (pendingCreateId.value) {
        const created = probes.find(task => task.id === pendingCreateId.value)
        if (created) {
          seenPendingCreateId.value = pendingCreateId.value
        }
        else if (seenPendingCreateId.value === pendingCreateId.value) {
          if (!hasUnsavedChanges.value)
            applyResetDraft(false)
          else
            markPendingCreateRemoved(pendingCreateId.value, draft.value.name || pendingCreateId.value)
        }
      }
      return
    }
    const live = probes.find(task => task.id === draft.value.id)
    if (!live) {
      if (!hasUnsavedChanges.value) {
        applyResetDraft(false)
        editorOpen.value = false
      }
      return
    }
    if (!hasUnsavedChanges.value) {
      applyEditTask(live, false)
      return
    }
    if (!isProbeDraftDirty(draft.value, live, false, scopeMode.value, initialNodeScopeMode(live)))
      baseline.value = cloneProbeTask(live)
  },
)

function isStayingOnProbesSection(to: RouteLocationNormalized): boolean {
  return to.name === 'admin' && to.query.section === 'probes'
}

const draftGuard = useAdminDraftGuard({
  isLoggedIn: () => auth.loggedIn,
  isDirty: () => hasUnsavedChanges.value,
  isBusy: () => busy.value,
  isStayingInSameContext: isStayingOnProbesSection,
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
  if (!action)
    return '放弃修改并离开'
  if (action.kind === 'refresh')
    return '放弃修改并刷新'
  if (action.kind === 'switch')
    return '放弃修改并切换'
  return '放弃修改并离开'
})

const unregisterDraft = draftRegistry?.register({
  section: 'probes',
  isDirty: () => hasUnsavedChanges.value,
  isBusy: () => busy.value,
  requestRefresh: triggerEl => draftGuard.requestRefresh(async () => {
    const confirmedId = draft.value.id
    const confirmedRevision = editRevision.value
    refreshBusy.value = true
    saveAction.clearFeedback()
    try {
      await props.refresh()
      if (draft.value.id !== confirmedId || editRevision.value !== confirmedRevision)
        return
      pendingUncertainSave.value = null
      const live = confirmedId
        ? props.probes.find(task => task.id === confirmedId)
        : undefined
      if (live) {
        applyEditTask(live, false)
      }
      else {
        applyResetDraft(false)
        editorOpen.value = false
      }
    }
    catch (cause) {
      saveError.value = cause instanceof Error
        ? cause.message
        : String(cause)
    }
    finally {
      refreshBusy.value = false
    }
  }, triggerEl),
})

onBeforeUnmount(() => {
  unregisterDraft?.()
})

function startCreateTask(event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  if (editorOpen.value && !draft.value.id) {
    focusFormHeading()
    return
  }
  draftGuard.requestSwitch(
    '__new__',
    '新增探测任务',
    () => {
      editorReturnOrigin = { kind: 'create' }
      applyResetDraft(true)
      editorOpen.value = true
    },
    triggerEl,
    focusFormHeading,
  )
}

function editTask(task: ProbeTask, event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  if (editorOpen.value && draft.value.id === task.id) {
    focusFormHeading()
    return
  }
  draftGuard.requestSwitch(
    task.id,
    `探测任务「${task.name}」`,
    () => {
      editorReturnOrigin = { kind: 'task', id: task.id }
      applyEditTask(task)
      editorOpen.value = true
    },
    triggerEl,
    focusFormHeading,
  )
}

function cancelEdit(event?: MouseEvent): void {
  if (busy.value)
    return
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  if (triggerEl)
    triggerEl.focus()
  draftGuard.requestSwitch(
    '__list__',
    '探测任务列表',
    () => {
      applyResetDraft(true)
      editorOpen.value = false
    },
    triggerEl,
    focusAfterEditorClose,
  )
}

function handleScopeModeUpdate(value: NodeScopeMode): void {
  scopeMode.value = value
  saveValidationError.value = ''
}

function handleSelectedNodesUpdate(value: string[]): void {
  draft.value.node_ids = value
  saveValidationError.value = ''
}

function handleConfirmGlobalUpdate(value: boolean): void {
  confirmGlobalScope.value = value
  saveValidationError.value = ''
}

function openRemove(task: ProbeTask): void {
  if (busy.value)
    return
  if (deleteOutcome.value === 'failed' || deleteOutcome.value === 'saved')
    deleteAction.clearFeedback()
  removingTarget.value = {
    id: task.id,
    name: task.name,
  }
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

async function save(): Promise<void> {
  if (editingTaskMissing.value)
    return
  saveValidationError.value = ''
  const scopeError = validateScopedNodeSelection({
    guardGlobalScope: guardGlobalScope.value,
    scopeMode: scopeMode.value,
    selectedIds: draft.value.node_ids,
    enabled: draft.value.enabled,
    confirmGlobalScope: confirmGlobalScope.value,
    nodes: props.nodes,
  })
  if (scopeError) {
    saveValidationError.value = scopeError
    saveSuccess.value = ''
    return
  }
  const wasExisting = Boolean(draft.value.id)
  if (!wasExisting && !pendingCreateId.value)
    pendingCreateId.value = createClientUuid()
  const targetId = wasExisting
    ? draft.value.id
    : pendingCreateId.value
  const submitted = cloneProbeTask({
    ...draft.value,
    id: targetId,
    node_ids: effectiveScopedNodeIds(scopeMode.value, draft.value.node_ids),
  })
  const submittedRevision = editRevision.value
  const editorEl = editorSectionRef.value
  const startedInsideEditor = isEditorFocusActive(editorEl)
  pendingUncertainSave.value = null
  let closedEditor = false
  const result = await saveAction.run(async () => {
    await getSharedApi().post('admin/probes', submitted)
  }, {
    message: '已保存探测任务',
    onCommitted: () => {
      applyResetDraft(false)
      editorOpen.value = false
      closedEditor = true
    },
  })
  if (closedEditor && !editorOpen.value) {
    if (shouldRestoreClosedEditorFocus(startedInsideEditor, editorEl))
      focusAfterEditorClose()
    else
      editorReturnOrigin = null
  }
  if (result === 'uncertain') {
    if (shouldGuardGlobalScope(submitted)) {
      unverifiedScopedTarget.value = {
        id: targetId,
        nodeIds: [...submitted.node_ids],
        enabled: Boolean(submitted.enabled),
      }
    }
    pendingUncertainSave.value = {
      targetId,
      wasExisting,
      name: submitted.name,
      submitted,
      revision: submittedRevision,
      message: saveError.value,
      resyncError: '',
    }
  }
}

async function resyncSave(event?: MouseEvent): Promise<void> {
  saveValidationError.value = ''
  const pending = pendingUncertainSave.value
  if (!pending) {
    await saveAction.resync('已重新同步最新状态')
    return
  }
  const triggerEl = event?.currentTarget instanceof HTMLElement
    ? event.currentTarget
    : null
  const editorEl = editorSectionRef.value
  const startedInsideEditor = isEditorFocusActive(editorEl, triggerEl)
  let closedEditor = false
  pending.resyncError = ''
  const ok = await saveAction.resync({
    verify: () => {
      pendingUncertainSave.value = null
      const fresh = props.probes.find(task => task.id === pending.targetId)
      if (fresh && shouldGuardGlobalScope(fresh) && unverifiedScopedTarget.value?.id === pending.targetId)
        unverifiedScopedTarget.value = null
      if (!fresh) {
        return {
          resolved: true,
          message: pending.wasExisting
            ? `已核实：探测任务「${pending.name}」已不存在`
            : `已同步最新状态：列表中尚未出现新探测任务「${pending.name}」，已保留当前输入与同一标识，请核对后再决定是否重新保存。`,
        }
      }
      const applied = !isProbeDraftDirty(pending.submitted, fresh, false)
      const sameDraftContext = pending.wasExisting
        ? draft.value.id === pending.targetId
        : !draft.value.id && pendingCreateId.value === pending.targetId
      const editedAfterSubmit = sameDraftContext && editRevision.value !== pending.revision
      if (applied) {
        if (sameDraftContext) {
          if (editedAfterSubmit) {
            if (!pending.wasExisting) {
              draft.value.id = fresh.id
              pendingCreateId.value = ''
              seenPendingCreateId.value = ''
            }
            baseline.value = cloneProbeTask(fresh)
          }
          else if (pending.wasExisting) {
            applyEditTask(fresh, false)
          }
          else {
            applyResetDraft(false)
            editorOpen.value = false
            closedEditor = true
          }
        }
        if (pending.wasExisting) {
          return {
            resolved: true,
            message: editedAfterSubmit
              ? `已核实：上次提交的探测任务「${pending.name}」修改已在服务端生效；您之后的新修改已保留，尚未保存。`
              : `已核实：探测任务「${pending.name}」的修改已在服务端生效`,
          }
        }
        return {
          resolved: true,
          message: editedAfterSubmit
            ? `已核实：新探测任务「${pending.name}」已创建；您之后的新修改已保留，尚未保存。`
            : `已核实：新探测任务「${pending.name}」已在服务端创建`,
        }
      }
      if (sameDraftContext && !pending.wasExisting) {
        draft.value.id = fresh.id
        pendingCreateId.value = ''
        seenPendingCreateId.value = ''
        baseline.value = cloneProbeTask(fresh)
      }
      return {
        resolved: true,
        message: `已同步最新状态：服务端探测任务「${pending.name}」与刚才提交不一致，已保留当前输入，请核对后再决定是否重新保存。`,
      }
    },
  })
  if (closedEditor && !editorOpen.value) {
    if (shouldRestoreClosedEditorFocus(startedInsideEditor, editorEl))
      focusAfterEditorClose()
    else
      editorReturnOrigin = null
  }
  if (!ok && pendingUncertainSave.value)
    pendingUncertainSave.value.resyncError = saveResyncError.value
}

async function remove(): Promise<void> {
  if (!removingTarget.value || activeRemovingUncertain.value || removingTargetInvalidReason.value)
    return
  const sessionGen = getSessionGeneration()
  const { id, name } = removingTarget.value
  const key = `probes:${id}`
  let committedDelete = false
  const result = await deleteAction.run(async () => {
    await getSharedApi().post(`admin/probes/${encodeURIComponent(id)}/delete`)
  }, {
    message: `已删除探测任务「${name}」`,
    riskyWrite: true,
    // Backend delete_monitoring_config commits probe deletion before optional metrics cleanup, which can return structured 503.
    isUncertainError: cause => cause instanceof ApiError && cause.statusCode === 503,
    uncertainMessage: detail => `删除探测任务「${name}」结果未确认（${detail}）。请先重新同步核对当前列表，勿直接重复提交。`,
    onCommitted: () => {
      if (!isSameActiveSession(sessionGen, auth.loggedIn))
        return
      removingTarget.value = null
      unlockUncertainDelete(key)
      committedDelete = true
    },
  })
  if (committedDelete && isSameActiveSession(sessionGen, auth.loggedIn)) {
    if (effectiveEditingId.value === id) {
      applyResetDraft(false)
      editorOpen.value = false
    }
    emit('probeDeleted', id)
    return
  }
  if (result === 'uncertain') {
    setProbeDeleteUncertainLock(sessionGen, auth.loggedIn, {
      key,
      kind: 'probes',
      id,
      name,
      message: deleteError.value,
      resyncError: '',
    })
  }
}

async function resyncDelete(entry?: PendingUncertainConfigDeleteLock<'probes'>): Promise<void> {
  if (!entry) {
    await deleteAction.resync('已重新同步最新状态')
    return
  }
  const sessionGen = getSessionGeneration()
  const targetWasDirtyBeforeResync = effectiveEditingId.value === entry.id && hasUnsavedChanges.value
  entry.resyncError = ''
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
      const exists = props.probes.some(task => task.id === entry.id)
      if (!exists) {
        if (removingTarget.value?.id === entry.id)
          removingTarget.value = null
        verifiedDeleted = true
        return {
          resolved: true,
          message: `已核实：探测任务「${entry.name}」已删除`,
        }
      }
      return {
        resolved: true,
        message: `已核对最新状态：探测任务「${entry.name}」仍存在，可确认后再决定是否重试删除。`,
      }
    },
  })
  if (verifiedDeleted && isSameActiveSession(sessionGen, auth.loggedIn)) {
    // Read-only resync must preserve dirty user edits (surfaced via editingTaskMissing) and block old UUID resurrection.
    if (effectiveEditingId.value === entry.id) {
      if (!targetWasDirtyBeforeResync && !hasUnsavedChanges.value) {
        applyResetDraft(false)
        editorOpen.value = false
      }
      else {
        markPendingCreateRemoved(entry.id, entry.name)
      }
    }
    return
  }
  if (!ok && deleteResyncError.value && isSameActiveSession(sessionGen, auth.loggedIn) && pendingDeleteLocks.value[entry.key])
    pendingDeleteLocks.value[entry.key]!.resyncError = deleteResyncError.value
}
</script>

<template>
  <section aria-labelledby="probes-title" class="space-y-4">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <h2 id="probes-title" ref="sectionHeadingRef" tabindex="-1" class="text-lg font-semibold tracking-tight outline-none">
        探测任务
      </h2>
      <div class="flex flex-wrap items-center gap-2">
        <Button
          v-if="visibleNodes.length"
          type="button"
          variant="outline"
          class="min-h-11"
          :aria-expanded="showHistory"
          aria-controls="probe-history-panel"
          @click="showHistory = !showHistory"
        >
          {{ showHistory ? '收起历史结果' : '查看历史结果' }}
        </Button>
        <Button :ref="setCreateTaskButtonRef" type="button" class="min-h-11" :disabled="busy" @click="startCreateTask($event)">
          新增任务
        </Button>
      </div>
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
      <div v-for="entry in activeDeleteLocks" :key="entry.key" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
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
    <div v-if="!editorOpen && (saveAlert || showSaveResync)" class="flex flex-wrap items-center gap-2 rounded-xl border border-destructive/40 bg-card p-3">
      <p v-if="saveAlert" role="alert" class="text-sm text-destructive">
        {{ saveAlert }}
      </p>
      <Button v-if="showSaveResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncSave">
        重新同步
      </Button>
    </div>
    <p v-if="!editorOpen && saveSuccess" role="status" class="rounded-xl border border-border/80 bg-card px-3.5 py-2.5 text-sm text-success">
      {{ saveSuccess }}
    </p>

    <div class="overflow-hidden rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
      <p v-if="!probes.length" class="p-4 text-sm text-muted-foreground">
        尚无探测任务。点击右上角“新增任务”创建后，Agent 会按配置主动探测并上报结果。
      </p>
      <template v-else>
        <div
          aria-hidden="true"
          class="hidden border-b border-border/70 bg-muted/25 px-4 py-2.5 text-xs font-medium text-muted-foreground md:grid md:grid-cols-[minmax(0,2.2fr)_5rem_5.5rem_minmax(0,1.25fr)_5.5rem_auto] md:items-center md:gap-3"
        >
          <span>任务与目标</span>
          <span>显示顺序</span>
          <span>间隔</span>
          <span>执行节点</span>
          <span>状态</span>
          <span class="text-right">操作</span>
        </div>
        <ul aria-label="探测任务列表" class="divide-y divide-border/70">
          <li
            v-for="task in probes"
            :key="task.id"
            :data-editing="editorOpen && draft.id === task.id ? 'true' : undefined"
            class="flex flex-col gap-3 px-4 py-3.5 transition-colors md:grid md:grid-cols-[minmax(0,2.2fr)_5rem_5.5rem_minmax(0,1.25fr)_5.5rem_auto] md:items-center md:gap-3"
            :class="editorOpen && draft.id === task.id ? 'bg-emerald-500/8 dark:bg-emerald-500/12' : ''"
          >
            <div class="min-w-0 space-y-1">
              <div class="flex flex-wrap items-center gap-1.5">
                <p class="font-medium break-words">
                  {{ task.name }}
                </p>
                <Badge v-if="editorOpen && draft.id === task.id" variant="default">
                  正在编辑
                </Badge>
                <Badge v-if="editorOpen && draft.id === task.id && hasUnsavedChanges" variant="outline">
                  未保存
                </Badge>
              </div>
              <div class="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                <span class="rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] font-medium text-foreground">
                  {{ task.kind.toUpperCase() }}
                </span>
                <span class="break-all">{{ task.target }}</span>
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-3 text-xs text-muted-foreground md:contents md:text-sm">
              <span class="md:text-foreground">
                <span class="md:hidden">顺序 </span>{{ task.weight }}
              </span>
              <span class="md:text-foreground">
                {{ task.interval_seconds }} 秒
              </span>
              <div class="flex flex-wrap items-center gap-1.5 text-xs">
                <span class="text-foreground">{{ scopeSummary(task).label }}</span>
                <Badge v-if="scopeSummary(task).warningLabel" variant="destructive">
                  {{ scopeSummary(task).warningLabel }}
                </Badge>
              </div>
              <span class="inline-flex items-center gap-1.5 text-xs font-medium">
                <span
                  class="size-2 shrink-0 rounded-full"
                  :class="task.enabled ? 'bg-emerald-600 dark:bg-emerald-400' : 'bg-muted-foreground/50'"
                  aria-hidden="true"
                />
                <span :class="task.enabled ? 'text-emerald-800 dark:text-emerald-300' : 'text-muted-foreground'">
                  {{ task.enabled ? '已启用' : '已停用' }}
                </span>
              </span>
            </div>

            <div class="flex flex-wrap items-center justify-end gap-2">
              <Button :ref="el => setTaskEditButtonRef(task.id, el)" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="editTask(task, $event)">
                编辑
              </Button>
              <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="openRemove(task)">
                删除
              </Button>
            </div>
          </li>
        </ul>
      </template>
    </div>

    <p class="text-xs text-muted-foreground">
      按显示顺序升序排列，同值按创建顺序；历史延迟趋势图按需通过「查看历史结果」打开，避免首屏过长。
    </p>

    <section v-if="editorOpen" ref="editorSectionRef" class="space-y-4 rounded-xl border border-border/80 bg-card p-4 text-card-foreground shadow-2xs">
      <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border/70 pb-3">
        <div class="flex flex-wrap items-center gap-2">
          <Button
            type="button"
            variant="ghost"
            class="-ml-2 min-h-10 px-2 text-emerald-800 hover:text-emerald-900 dark:text-emerald-300 dark:hover:text-emerald-200"
            :disabled="busy"
            @click="cancelEdit($event)"
          >
            <Icon icon="lucide:arrow-left" class="size-4" aria-hidden="true" />
            返回探测任务
          </Button>
          <h3 ref="formHeadingRef" tabindex="-1" class="text-base font-semibold outline-none">
            {{ draft.id ? '编辑探测任务' : '新增探测任务' }}
          </h3>
          <Badge v-if="draft.id && (baseline.name || removedTaskName)" variant="secondary">
            {{ baseline.name || removedTaskName }}
          </Badge>
          <Badge v-if="hasUnsavedChanges" variant="outline">
            未保存
          </Badge>
        </div>
      </div>

      <p v-if="editingTaskMissing" role="alert" class="rounded-lg border border-destructive/40 p-3 text-sm text-destructive">
        当前正在编辑的探测任务「{{ baseline.name || removedTaskName || draft.id }}」在最新同步中已不存在，无法继续保存。当前未保存输入仍保留在表单中供核对或复制，请点击“取消编辑”返回列表。
      </p>
      <p v-else-if="hasUnsavedChanges" role="status" class="flex items-center gap-2 text-sm text-amber-800 dark:text-amber-300">
        <span class="size-2 shrink-0 rounded-full bg-amber-500" aria-hidden="true" />
        有未保存修改；切换编辑对象、切换栏目或主动刷新前会提示确认。
      </p>

      <form class="space-y-4" :aria-busy="busy" @submit.prevent="save">
        <fieldset :disabled="busy" class="m-0 grid gap-4 border-0 p-0 sm:grid-cols-2 lg:grid-cols-3">
          <legend class="sr-only">
            探测任务参数
          </legend>
          <label class="grid gap-1.5 text-sm">名称<Input v-model="draft.name" class="h-11" required maxlength="128" /></label>
          <label class="grid gap-1.5 text-sm">类型<SelectControl v-model="draft.kind" aria-label="类型" :disabled="busy" :options="[{ value: 'icmp', label: 'ICMP' }, { value: 'tcp', label: 'TCP' }, { value: 'http', label: 'HTTP / HTTPS' }]" /></label>
          <label class="grid gap-1.5 text-sm">目标<Input v-model="draft.target" class="h-11" :placeholder="targetPlaceholder" maxlength="2048" required /></label>
          <div class="grid gap-1.5 text-sm">
            <label for="probe-weight-input">显示顺序</label>
            <Input
              id="probe-weight-input"
              v-model.number="draft.weight"
              class="h-11"
              type="number"
              min="-100000"
              max="100000"
              step="1"
              aria-describedby="probe-weight-help"
              required
            />
            <p id="probe-weight-help" class="text-xs text-muted-foreground">
              数值越小越靠前，同值按创建顺序；探测频率由间隔控制。
            </p>
          </div>
          <label class="grid gap-1.5 self-start text-sm">间隔（秒）<Input v-model="draft.interval_seconds" class="h-11" type="number" min="5" max="3600" required /></label>
          <label class="grid gap-1.5 self-start text-sm">超时（秒）<Input v-model="draft.timeout_seconds" class="h-11" type="number" min="1" :max="Math.min(30, draft.interval_seconds)" required /></label>
          <label class="flex min-h-11 items-center gap-2 text-sm sm:col-span-2 lg:col-span-3">
            <input v-model="draft.enabled" type="checkbox" class="size-4 accent-primary">
            启用任务
          </label>
        </fieldset>

        <AdminNodeScopeSelector
          id-prefix="probe-nodes"
          legend="执行节点"
          :nodes="props.nodes"
          :options="assignableNodes"
          :scope-mode="scopeMode"
          :selected-ids="draft.node_ids"
          :disabled="busy"
          :needs-global-confirmation="needsGlobalConfirmation"
          :confirm-global-scope="confirmGlobalScope"
          global-confirm-warning="当前任务将应用于所有活动节点（含之后注册）且处于启用状态。为避免静默扩大探测范围，请选择活动节点、保持停用，或显式确认改为应用于所有活动节点。"
          :reset-nonce="selectorResetNonce"
          @update:scope-mode="handleScopeModeUpdate"
          @update:selected-ids="handleSelectedNodesUpdate"
          @update:confirm-global-scope="handleConfirmGlobalUpdate"
        />

        <div class="space-y-2 border-t border-border/70 pt-3.5">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex flex-wrap items-center gap-2">
              <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="cancelEdit($event)">
                取消编辑
              </Button>
              <button
                v-if="draft.id && !editingTaskMissing"
                type="button"
                class="inline-flex min-h-11 items-center rounded-md px-2 text-sm font-medium text-destructive transition-colors hover:bg-destructive/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50"
                :disabled="busy"
                @click="openRemove(liveEditingTask ?? draft)"
              >
                删除此任务…
              </button>
            </div>
            <div class="flex flex-wrap items-center gap-2">
              <span v-if="needsGlobalConfirmation && !confirmGlobalScope" class="text-xs text-amber-800 dark:text-amber-300">
                请先勾选上方范围扩大确认
              </span>
              <Button v-if="showSaveResync" type="button" variant="outline" class="min-h-11" :disabled="busy" @click="resyncSave($event)">
                重新同步
              </Button>
              <Button type="submit" class="min-h-11" :disabled="busy || editingTaskMissing || (needsGlobalConfirmation && !confirmGlobalScope)">
                {{ saveBusy ? '正在保存…' : '保存任务' }}
              </Button>
            </div>
          </div>
          <p v-if="saveValidationError" role="alert" class="text-sm text-destructive">
            {{ saveValidationError }}
          </p>
          <p v-if="saveAlert" role="alert" class="text-sm text-destructive">
            {{ saveAlert }}
          </p>
          <p v-if="saveSuccess" role="status" class="text-sm text-success">
            {{ saveSuccess }}
          </p>
        </div>
      </form>
    </section>

    <section v-if="showHistory && visibleNodes.length" id="probe-history-panel" aria-label="探测历史结果" class="space-y-4 rounded-xl border border-border/80 bg-card p-4 text-card-foreground shadow-2xs">
      <div class="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between sm:gap-4">
        <label for="probe-result-node" class="text-sm font-semibold">
          历史延迟结果 · 选择节点
        </label>
        <div class="grid w-full sm:w-64">
          <SelectControl id="probe-result-node" v-model="resultNode" aria-label="选择节点" :options="visibleNodes.map(node => ({ value: node.id, label: node.name }))" />
        </div>
      </div>
      <ProbeHistory v-if="resultNode" :uuid="resultNode" />
    </section>

    <Dialog :open="draftGuardOpen" @update:open="value => { if (!value) cancelDraftGuard() }">
      <DialogContent @close-auto-focus="restoreDraftGuardFocus">
        <DialogHeader>
          <DialogTitle>放弃未保存修改？</DialogTitle>
          <DialogDescription v-if="draftGuardSwitchTarget">
            切换到 {{ draftGuardSwitchTarget }} 会丢弃当前探测任务表单未保存的修改，不会保存任何更改。
          </DialogDescription>
          <DialogDescription v-else-if="draftGuardPending?.kind === 'refresh'">
            刷新管理数据会丢弃当前探测任务表单未保存的修改，不会保存任何更改。
          </DialogDescription>
          <DialogDescription v-else>
            离开探测栏目会丢弃当前探测任务表单未保存的修改，不会保存任何更改。
          </DialogDescription>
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
      <DialogContent :show-close="!busy" @interact-outside="event => { if (busy) event.preventDefault() }" @escape-key-down="event => { if (busy) event.preventDefault() }">
        <DialogHeader>
          <DialogTitle>删除探测任务</DialogTitle>
          <DialogDescription>确认删除“{{ removingTarget?.name }}”？Agent 将停止执行此任务。</DialogDescription>
        </DialogHeader>
        <p v-if="removingDiscardsActiveDraft && !removingTargetInvalidReason" class="text-sm text-muted-foreground">
          当前表单中针对此探测任务的未保存修改也会一并丢弃。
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
            {{ deleteBusy ? '正在删除…' : '确认删除探测任务' }}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </section>
</template>
