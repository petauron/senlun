<script setup lang="ts">
import type { CSSProperties, HTMLAttributes } from 'vue'
import type { DataTooltipPlacement, TooltipBridgeInsets } from './position'
import { computed, inject, onBeforeUnmount, ref, useId, useSlots, watch } from 'vue'
import { cn } from '@/lib/utils'
import { dataTooltipGroupKey } from './group'
import { computeTooltipBridgeInsets, computeTooltipPosition, isAnchorOutsideViewport } from './position'

type BridgeCssVar = '--data-tooltip-bridge-size' | '--data-tooltip-bridge-start' | '--data-tooltip-bridge-end'
type TooltipStyle = CSSProperties & Partial<Record<BridgeCssVar, string>>

interface Props {
  /** 提示文本，留空且无 #content 插槽时不渲染气泡 */
  content?: string
  /** 气泡相对触发元素的方位 */
  placement?: DataTooltipPlacement
  /** 气泡宽度，number 视为 px；默认由内容撑起 */
  width?: number | string
  /** 气泡高度，number 视为 px；默认由内容撑起 */
  height?: number | string
  /** 包裹元素标签，默认 div */
  as?: string
  /** 包裹元素的附加类 */
  class?: HTMLAttributes['class']
  /** 气泡的附加类 */
  contentClass?: HTMLAttributes['class']
  /** Let informational tooltips inside navigable cards preserve card clicks. */
  stopClickPropagation?: boolean
  /** 显式禁用气泡渲染与关联 */
  disabled?: boolean
  /** 将 aria-describedby 绑定到包裹元素还是通过默认插槽显式绑定到真实焦点控件 */
  describeTarget?: 'root' | 'slot'
  /** 为可聚焦控件常驻隐藏描述节点，确保获焦瞬间即可被辅助技术读取 */
  persistDescription?: boolean
  /** 保留调用方已有的 aria-describedby 关联 */
  ariaDescribedby?: string
  /** 允许指针从触发元素移入提示内容 */
  hoverableContent?: boolean
  /** 仅在触发元素与气泡间隙内对齐悬浮桥，避免越入同排相邻按钮 */
  alignBridgeToTrigger?: boolean
}

const props = withDefaults(defineProps<Props>(), {
  placement: 'top',
  as: 'div',
  stopClickPropagation: true,
  disabled: false,
  describeTarget: 'root',
  persistDescription: false,
  hoverableContent: true,
  alignBridgeToTrigger: false,
})
defineSlots<{
  default?: (props: { describedBy: string | undefined }) => unknown
  content?: () => unknown
}>()
const slots = useSlots()

const HOVER_CLOSE_DELAY_MS = 120

const tooltipId = useId()
const group = inject(dataTooltipGroupKey, null)
const rootRef = ref<HTMLElement | null>(null)
const tooltipRef = ref<HTMLElement | null>(null)
const isTouchOpen = ref(false)
const isHoverOpen = ref(false)
const isFocusOpen = ref(false)
const isAnchorOffscreen = ref(false)
const tooltipPosition = ref<{ top: number, left: number, placement: DataTooltipPlacement }>({
  top: 0,
  left: 0,
  placement: props.placement,
})
const bridgeInsets = ref<TooltipBridgeInsets | null>(null)

let lastTouchOpenAt = 0
let shouldStopNextClick = false
let closeHoverTimer: ReturnType<typeof setTimeout> | null = null
let positionFrame: number | null = null
let isDisposed = false

const hasTooltip = computed(() => !props.disabled && Boolean(props.content || slots.content))
const isGroupActive = computed(() => !group || group.value === tooltipId)
const isVisible = computed(() => hasTooltip.value && isGroupActive.value && (isTouchOpen.value || isHoverOpen.value || isFocusOpen.value))
const isRenderedOpen = computed(() => isVisible.value && !isAnchorOffscreen.value)
const activeDescribedBy = computed(() => {
  if (!hasTooltip.value)
    return undefined
  return props.persistDescription || isVisible.value
    ? tooltipId
    : undefined
})
const rootDescribedBy = computed(() => {
  const caller = props.ariaDescribedby?.trim() ?? ''
  const own = props.describeTarget === 'root'
    ? activeDescribedBy.value ?? ''
    : ''
  const merged = [caller, own].filter(Boolean).join(' ')
  return merged || undefined
})

const tooltipStyle = computed<TooltipStyle>(() => {
  const style: TooltipStyle = {
    top: `${tooltipPosition.value.top}px`,
    left: `${tooltipPosition.value.left}px`,
  }
  if (!isRenderedOpen.value)
    style.display = 'none'
  if (props.width != null) {
    style.width = typeof props.width === 'number'
      ? `${props.width}px`
      : props.width
  }
  if (props.height != null) {
    style.height = typeof props.height === 'number'
      ? `${props.height}px`
      : props.height
  }
  if (props.alignBridgeToTrigger && bridgeInsets.value) {
    style['--data-tooltip-bridge-size'] = `${bridgeInsets.value.size}px`
    style['--data-tooltip-bridge-start'] = `${bridgeInsets.value.start}px`
    style['--data-tooltip-bridge-end'] = `${bridgeInsets.value.end}px`
  }
  return style
})

function isTouchLikePointer(event: PointerEvent) {
  const hasCoarsePointer = typeof window !== 'undefined'
    && typeof window.matchMedia === 'function'
    && window.matchMedia('(hover: none), (pointer: coarse)').matches

  return event.pointerType !== 'mouse' || hasCoarsePointer
}

function cancelScheduledHoverClose() {
  if (closeHoverTimer !== null) {
    clearTimeout(closeHoverTimer)
    closeHoverTimer = null
  }
}

function cancelScheduledPositionUpdate() {
  if (typeof window !== 'undefined' && positionFrame !== null) {
    window.cancelAnimationFrame(positionFrame)
    positionFrame = null
  }
}

function closeHover() {
  cancelScheduledHoverClose()
  if (!props.hoverableContent) {
    isHoverOpen.value = false
    return
  }
  closeHoverTimer = setTimeout(() => {
    closeHoverTimer = null
    isHoverOpen.value = false
  }, HOVER_CLOSE_DELAY_MS)
}

function updatePosition() {
  const root = rootRef.value
  const tooltip = tooltipRef.value
  if (isDisposed || !isVisible.value || !root || !tooltip || typeof window === 'undefined')
    return

  const triggerRect = root.getBoundingClientRect()
  const viewport = {
    width: window.innerWidth,
    height: window.innerHeight,
  }
  if (isAnchorOutsideViewport(triggerRect, viewport)) {
    isAnchorOffscreen.value = true
    return
  }
  if (isAnchorOffscreen.value) {
    isAnchorOffscreen.value = false
    return
  }

  const tooltipRect = tooltip.getBoundingClientRect()
  const tooltipSize = {
    width: tooltipRect.width,
    height: tooltipRect.height,
  }
  const nextPosition = computeTooltipPosition(triggerRect, tooltipSize, viewport, props.placement)
  tooltipPosition.value = nextPosition
  bridgeInsets.value = props.alignBridgeToTrigger
    ? computeTooltipBridgeInsets(triggerRect, tooltipSize, nextPosition)
    : null
}

function scheduleFramePositionUpdate() {
  if (typeof window === 'undefined' || isDisposed || !isVisible.value || positionFrame !== null)
    return
  positionFrame = window.requestAnimationFrame(() => {
    positionFrame = null
    updatePosition()
  })
}

function activateInGroup() {
  if (group)
    group.value = tooltipId
}

function closeTooltip() {
  cancelScheduledHoverClose()
  isTouchOpen.value = false
  isHoverOpen.value = false
  isFocusOpen.value = false
  isAnchorOffscreen.value = false
}

function removeActiveListeners() {
  cancelScheduledHoverClose()
  cancelScheduledPositionUpdate()
  if (typeof document !== 'undefined') {
    document.removeEventListener('pointerdown', handleDocumentPointerDown, true)
    document.removeEventListener('keydown', handleDocumentKeydown)
  }
  if (typeof window !== 'undefined') {
    window.removeEventListener('scroll', scheduleFramePositionUpdate, true)
    window.removeEventListener('resize', scheduleFramePositionUpdate)
  }
}

function handleDocumentPointerDown(event: PointerEvent) {
  const target = event.target as Node | null
  if (!target || rootRef.value?.contains(target) || tooltipRef.value?.contains(target))
    return

  closeTooltip()
}

function handleDocumentKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape')
    closeTooltip()
}

function handlePointerDown(event: PointerEvent) {
  if (!hasTooltip.value || !isTouchLikePointer(event))
    return

  lastTouchOpenAt = Date.now()
  shouldStopNextClick = true
  cancelScheduledHoverClose()
  isTouchOpen.value = !isTouchOpen.value
  if (isTouchOpen.value)
    activateInGroup()
  isHoverOpen.value = false
  isFocusOpen.value = false
}

function handleClick(event: MouseEvent) {
  if (props.stopClickPropagation && shouldStopNextClick && Date.now() - lastTouchOpenAt < 800)
    event.stopPropagation()

  shouldStopNextClick = false
}

function handleTriggerPointerEnter(event: PointerEvent) {
  if (!hasTooltip.value || event.pointerType === 'touch')
    return
  activateInGroup()
  cancelScheduledHoverClose()
  isHoverOpen.value = true
}

function handleTriggerPointerLeave(event: PointerEvent) {
  if (event.pointerType === 'touch')
    return
  closeHover()
}

function handleTooltipPointerEnter() {
  if (!props.hoverableContent || !hasTooltip.value)
    return
  cancelScheduledHoverClose()
  isHoverOpen.value = true
}

function handleTooltipPointerLeave(event: PointerEvent) {
  if (event.pointerType === 'touch')
    return
  closeHover()
}

function handleFocusIn() {
  if (!hasTooltip.value)
    return
  activateInGroup()
  isFocusOpen.value = true
}

function handleFocusOut(event: FocusEvent) {
  const related = event.relatedTarget as Node | null
  if (related && (rootRef.value?.contains(related) || tooltipRef.value?.contains(related)))
    return
  isFocusOpen.value = false
}

watch(isGroupActive, (active) => {
  if (!active)
    closeTooltip()
}, { flush: 'sync' })

watch(isVisible, (visible) => {
  if (typeof document === 'undefined' || typeof window === 'undefined')
    return

  if (visible) {
    document.addEventListener('pointerdown', handleDocumentPointerDown, true)
    document.addEventListener('keydown', handleDocumentKeydown)
    window.addEventListener('scroll', scheduleFramePositionUpdate, true)
    window.addEventListener('resize', scheduleFramePositionUpdate)
    updatePosition()
    return
  }

  isAnchorOffscreen.value = false
  removeActiveListeners()
}, { flush: 'post' })

watch(isRenderedOpen, (shown) => {
  if (shown)
    updatePosition()
}, { flush: 'post' })

watch(
  () => [
    props.content,
    props.placement,
    props.width,
    props.height,
    props.alignBridgeToTrigger,
  ],
  () => {
    if (isVisible.value)
      scheduleFramePositionUpdate()
  },
)

watch(hasTooltip, (value) => {
  if (!value)
    closeTooltip()
})

onBeforeUnmount(() => {
  isDisposed = true
  removeActiveListeners()
})
</script>

<template>
  <component
    :is="as"
    ref="rootRef"
    data-slot="data-tooltip"
    :data-state="isRenderedOpen ? 'open' : 'closed'"
    :aria-describedby="rootDescribedBy"
    :class="cn('group/data-tooltip relative inline-block', props.class)"
    @pointerdown.capture="handlePointerDown"
    @pointerenter="handleTriggerPointerEnter"
    @pointerleave="handleTriggerPointerLeave"
    @focusin="handleFocusIn"
    @focusout="handleFocusOut"
    @click="handleClick"
  >
    <slot :described-by="props.describeTarget === 'slot' ? activeDescribedBy : undefined" />
    <Teleport to="body">
      <span
        v-if="hasTooltip && (persistDescription || isVisible)"
        :id="tooltipId"
        ref="tooltipRef"
        role="tooltip"
        data-slot="data-tooltip-content"
        :data-placement="tooltipPosition.placement"
        :class="cn(
          'data-tooltip-content fixed z-40 w-max max-w-[calc(100vw-1rem)] rounded bg-foreground/90 px-1.5 py-1 text-[10px] leading-normal text-background shadow-lg whitespace-normal break-words',
          props.contentClass,
          !props.hoverableContent && 'pointer-events-none',
        )"
        :style="tooltipStyle"
        @pointerenter="handleTooltipPointerEnter"
        @pointerleave="handleTooltipPointerLeave"
        @click.stop
      >
        <slot name="content">{{ content }}</slot>
      </span>
    </Teleport>
  </component>
</template>

<style scoped>
.data-tooltip-content::before {
  content: '';
  position: absolute;
}

.data-tooltip-content[data-placement='top']::before {
  left: var(--data-tooltip-bridge-start, 0);
  right: var(--data-tooltip-bridge-end, 0);
  top: 100%;
  height: var(--data-tooltip-bridge-size, 10px);
}

.data-tooltip-content[data-placement='bottom']::before {
  left: var(--data-tooltip-bridge-start, 0);
  right: var(--data-tooltip-bridge-end, 0);
  bottom: 100%;
  height: var(--data-tooltip-bridge-size, 10px);
}

.data-tooltip-content[data-placement='left']::before {
  top: var(--data-tooltip-bridge-start, 0);
  bottom: var(--data-tooltip-bridge-end, 0);
  left: 100%;
  width: var(--data-tooltip-bridge-size, 10px);
}

.data-tooltip-content[data-placement='right']::before {
  top: var(--data-tooltip-bridge-start, 0);
  bottom: var(--data-tooltip-bridge-end, 0);
  right: 100%;
  width: var(--data-tooltip-bridge-size, 10px);
}
</style>
