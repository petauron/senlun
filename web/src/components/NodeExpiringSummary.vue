<script setup lang="ts">
import type { NodeData } from '@/stores/nodes'
import type { ExpiringWindowDays } from '@/utils/nodeExpiry'
import { computed, nextTick, ref, useId, watch } from 'vue'
import { RouterLink } from 'vue-router'
import {
  collectExpiringNodes,
  DEFAULT_VISIBLE_EXPIRING_COUNT,
  EXPIRING_WINDOW_OPTIONS,
  filterExpiringNodes,
  MAX_EXPIRING_WINDOW_DAYS,
  summarizeExpiringCounts,
} from '@/utils/nodeExpiry'
import { hasRegion } from '@/utils/nodeHelpers'
import { getFlagSrc } from '@/utils/regionHelper'
import { useNow } from '@/utils/vueHelpers'

const props = defineProps<{ nodes: NodeData[], standalone?: boolean, nowMs?: number }>()

const fallbackNow = useNow({ interval: 60000 })
const effectiveNowMs = computed(() => props.nowMs ?? fallbackNow.value.getTime())
const open = ref(false)
const windowDays = ref<ExpiringWindowDays>(MAX_EXPIRING_WINDOW_DAYS)
const manualOnly = ref(false)
const showAll = ref(false)

const summaryId = useId()
const triggerId = `${summaryId}-trigger`
const panelId = `${summaryId}-panel`
const triggerButton = ref<HTMLButtonElement | null>(null)
const tableRef = ref<HTMLElement | null>(null)

watch([windowDays, manualOnly], () => {
  showAll.value = false
})

const baseItems = computed(() =>
  collectExpiringNodes(props.nodes, {
    nowMs: effectiveNowMs.value,
    windowDays: MAX_EXPIRING_WINDOW_DAYS,
    manualOnly: false,
  }),
)

const items = computed(() =>
  filterExpiringNodes(baseItems.value, {
    windowDays: windowDays.value,
    manualOnly: manualOnly.value,
  }),
)

const counts = computed(() => summarizeExpiringCounts(items.value))
const firstItem = computed(() => items.value[0] ?? null)

const visibleItems = computed(() =>
  showAll.value
    ? items.value
    : items.value.slice(0, DEFAULT_VISIBLE_EXPIRING_COUNT),
)

const hiddenCount = computed(() => Math.max(0, items.value.length - visibleItems.value.length))

const stripTone = computed<'critical' | 'warning' | 'soon'>(() => {
  if (counts.value.expired > 0 || counts.value.critical > 0)
    return 'critical'
  if (counts.value.warning > 0)
    return 'warning'
  return 'soon'
})

const severityBadges = computed(() => [
  { key: 'expired' as const, label: `${counts.value.expired} 已过期`, count: counts.value.expired },
  { key: 'critical' as const, label: `${counts.value.critical} 紧急(<7天)`, count: counts.value.critical },
  { key: 'warning' as const, label: `${counts.value.warning} 临近(<15天)`, count: counts.value.warning },
  { key: 'soon' as const, label: `${counts.value.soon} 30天内`, count: counts.value.soon },
].filter(badge => badge.count > 0))

function toggleDrawer(): void {
  open.value = !open.value
}

function closeDrawer(): void {
  open.value = false
  triggerButton.value?.focus()
}

function handleEscape(): void {
  if (!open.value)
    return
  closeDrawer()
}

async function toggleShowAll(): Promise<void> {
  const expanding = !showAll.value
  showAll.value = expanding
  if (!expanding)
    return
  await nextTick()
  const rows = tableRef.value?.querySelectorAll<HTMLAnchorElement>('a.expiring-row')
  rows?.[DEFAULT_VISIBLE_EXPIRING_COUNT]?.focus()
}
</script>

<template>
  <div
    v-if="baseItems.length > 0"
    class="expiring-summary"
    :class="{ 'is-standalone': props.standalone }"
    @keydown.esc="handleEscape"
  >
    <button
      :id="triggerId"
      ref="triggerButton"
      type="button"
      class="expiring-strip"
      :aria-expanded="open"
      :aria-controls="panelId"
      @click="toggleDrawer"
    >
      <span class="strip-main">
        <span class="strip-dot" :class="`tone-${stripTone}`" aria-hidden="true" />
        <strong class="strip-title">即将到期 · {{ items.length }} 个节点</strong>
        <span class="strip-summary">
          <template v-if="firstItem">
            {{ firstItem.severity === 'expired' ? '已逾期' : '最近' }}：{{ firstItem.node.name }}（{{ firstItem.countdownLabel }}）
          </template>
          <template v-else>
            当前筛选下无到期节点
          </template>
        </span>
      </span>
      <span class="strip-action">{{ open ? '收起 −' : '展开 ›' }}</span>
    </button>

    <section
      v-if="open"
      :id="panelId"
      class="expiring-drawer"
      aria-label="即将到期节点列表"
    >
      <div class="drawer-toolbar">
        <div v-if="severityBadges.length > 0" class="severity-pills">
          <span
            v-for="badge in severityBadges"
            :key="badge.key"
            class="severity-pill"
            :class="`severity-${badge.key}`"
          >
            {{ badge.label }}
          </span>
        </div>
        <div class="drawer-controls">
          <div class="window-group" role="group" aria-label="到期时间窗口">
            <button
              v-for="option in EXPIRING_WINDOW_OPTIONS"
              :key="option"
              type="button"
              class="filter-button"
              :aria-pressed="windowDays === option"
              @click="windowDays = option"
            >
              {{ option }}天
            </button>
          </div>
          <button
            type="button"
            class="filter-button manual-toggle"
            :aria-pressed="manualOnly"
            @click="manualOnly = !manualOnly"
          >
            仅手动续费
          </button>
        </div>
      </div>

      <p v-if="items.length === 0" class="drawer-empty">
        当前筛选下无到期节点
      </p>

      <div v-else ref="tableRef" class="expiring-table">
        <div class="expiring-columns expiring-headings">
          <span>节点</span>
          <span>分组</span>
          <span class="align-right">续费周期</span>
          <span class="align-right">到期日</span>
          <span class="align-right">剩余时间</span>
          <span aria-hidden="true" />
        </div>
        <RouterLink
          v-for="item in visibleItems"
          :key="item.node.uuid"
          :to="{ name: 'instance-detail', params: { id: item.node.uuid } }"
          class="expiring-columns expiring-row"
        >
          <span class="cell-node">
            <span
              class="status-dot"
              :class="item.node.online ? 'is-online' : 'is-offline'"
              aria-hidden="true"
            />
            <img
              v-if="hasRegion(item.node.region)"
              :src="getFlagSrc(item.node.region)"
              alt=""
              class="region-flag"
            >
            <span class="node-name">{{ item.node.name }}</span>
            <span v-if="item.node.auto_renewal" class="auto-badge">自动续费</span>
          </span>
          <span class="cell-group">{{ item.groupsText || '—' }}</span>
          <span class="cell-price">{{ item.priceText }}</span>
          <span class="cell-date">{{ item.expiryDateText }}</span>
          <span class="cell-countdown">
            <span class="countdown-pill" :class="`severity-${item.severity}`">{{ item.countdownLabel }}</span>
          </span>
          <span class="cell-arrow" aria-hidden="true">›</span>
        </RouterLink>
      </div>

      <div v-if="items.length > DEFAULT_VISIBLE_EXPIRING_COUNT" class="drawer-footer">
        <span>共 {{ items.length }} 个节点（跨全部分组统计）</span>
        <button
          type="button"
          class="toggle-more"
          :aria-expanded="showAll"
          @click="toggleShowAll"
        >
          {{ showAll ? '收起多余项' : `展开其余 ${hiddenCount} 个 ›` }}
        </button>
      </div>
    </section>
  </div>
</template>

<style scoped>
.expiring-summary {
  --expiring-critical-text: #be123c;
  --expiring-critical-bg: #fff1f2;
  --expiring-critical-border: #fecdd3;
  --expiring-warning-text: #b45309;
  --expiring-warning-bg: #fffbeb;
  --expiring-warning-border: #fde68a;
  --expiring-soon-text: #475569;
  --expiring-soon-bg: #f8fafc;
  --expiring-soon-border: #e2e8f0;
  font-variant-numeric: tabular-nums;
}
:is(.dark .expiring-summary) {
  --expiring-critical-text: #fda4af;
  --expiring-critical-bg: rgb(244 63 94 / 14%);
  --expiring-critical-border: rgb(244 63 94 / 30%);
  --expiring-warning-text: #fcd34d;
  --expiring-warning-bg: rgb(245 158 11 / 14%);
  --expiring-warning-border: rgb(245 158 11 / 30%);
  --expiring-soon-text: #cbd5e1;
  --expiring-soon-bg: rgb(148 163 184 / 14%);
  --expiring-soon-border: rgb(148 163 184 / 26%);
}
.expiring-summary:not(.is-standalone) {
  margin-bottom: 12px;
  padding-bottom: 12px;
  border-bottom: 1px solid var(--border);
}
.expiring-summary.is-standalone {
  margin: 4px 16px 16px;
  padding: 14px 24px;
  background: var(--card);
  border: 1px solid var(--border);
  border-radius: 14px;
  color: var(--card-foreground);
}
.expiring-strip {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  padding: 2px 0;
  text-align: left;
  cursor: pointer;
}
.strip-main {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: 1;
  min-width: 0;
}
.strip-dot {
  width: 8px;
  height: 8px;
  border-radius: 9999px;
  flex-shrink: 0;
}
.strip-dot.tone-critical {
  background: var(--destructive);
}
.strip-dot.tone-warning {
  background: var(--warning);
}
.strip-dot.tone-soon {
  background: var(--muted-foreground);
}
.strip-title {
  flex-shrink: 0;
  font-size: 13px;
  font-weight: 600;
  color: var(--foreground);
}
.strip-summary {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12px;
  color: var(--muted-foreground);
}
.strip-action {
  flex-shrink: 0;
  font-size: 12px;
  color: var(--muted-foreground);
  white-space: nowrap;
}
.expiring-drawer {
  margin-top: 12px;
  padding: 12px 14px;
  border-radius: 10px;
  background: var(--muted);
  color: var(--foreground);
  font-size: 12px;
}
.drawer-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 12px;
  margin-bottom: 10px;
}
.severity-pills {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}
.severity-pill,
.countdown-pill {
  display: inline-flex;
  align-items: center;
  padding: 1px 7px;
  border: 1px solid transparent;
  border-radius: 9999px;
  font-size: 11px;
  line-height: 1.5;
  white-space: nowrap;
}
.severity-expired {
  font-weight: 600;
  color: var(--expiring-critical-text);
  background: var(--expiring-critical-bg);
  border-color: var(--expiring-critical-border);
}
.severity-critical {
  color: var(--expiring-critical-text);
  background: var(--expiring-critical-bg);
  border-color: var(--expiring-critical-border);
}
.severity-warning {
  color: var(--expiring-warning-text);
  background: var(--expiring-warning-bg);
  border-color: var(--expiring-warning-border);
}
.severity-soon {
  color: var(--expiring-soon-text);
  background: var(--expiring-soon-bg);
  border-color: var(--expiring-soon-border);
}
.drawer-controls {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  margin-left: auto;
}
.window-group {
  display: inline-flex;
  align-items: center;
  padding: 2px;
  border: 1px solid var(--border);
  border-radius: 7px;
  background: var(--card);
}
.filter-button {
  padding: 3px 8px;
  border-radius: 5px;
  font-size: 11px;
  line-height: 1.4;
  color: var(--muted-foreground);
  cursor: pointer;
}
.filter-button[aria-pressed='true'] {
  background: var(--accent);
  color: var(--foreground);
  font-weight: 550;
}
.manual-toggle {
  border: 1px solid var(--border);
  border-radius: 7px;
  padding: 4px 9px;
  background: var(--card);
}
.manual-toggle[aria-pressed='true'] {
  border-color: var(--ring);
}
.drawer-empty {
  padding: 12px 0 4px;
  text-align: center;
  color: var(--muted-foreground);
}
.expiring-table {
  display: flex;
  flex-direction: column;
}
.expiring-columns {
  display: grid;
  grid-template-columns: minmax(140px, 1.8fr) minmax(60px, 0.9fr) minmax(72px, auto) minmax(112px, auto) auto 14px;
  align-items: center;
  gap: 8px;
}
.expiring-headings {
  padding: 0 6px 6px;
  border-bottom: 1px solid var(--border);
  font-size: 11px;
  color: var(--muted-foreground);
}
.align-right {
  text-align: right;
}
.expiring-row {
  padding: 7px 6px;
  border-bottom: 1px solid var(--border);
  color: var(--foreground);
  text-decoration: none;
  border-radius: 4px;
}
.expiring-row:last-child {
  border-bottom: none;
}
.expiring-row:hover {
  background: var(--accent);
}
.cell-node {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.status-dot {
  width: 6px;
  height: 6px;
  border-radius: 9999px;
  flex-shrink: 0;
}
.status-dot.is-online {
  background: var(--success);
}
.status-dot.is-offline {
  background: var(--destructive);
}
.region-flag {
  width: 16px;
  height: 12px;
  object-fit: cover;
  border-radius: 2px;
  flex-shrink: 0;
}
.node-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 500;
}
.auto-badge {
  flex-shrink: 0;
  padding: 0 5px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--card);
  color: var(--muted-foreground);
  font-size: 10px;
  line-height: 1.5;
}
.cell-group {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted-foreground);
}
.cell-price,
.cell-date {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  text-align: right;
  color: var(--muted-foreground);
  white-space: nowrap;
}
.cell-countdown {
  display: flex;
  justify-content: flex-end;
}
.cell-arrow {
  text-align: right;
  color: var(--muted-foreground);
}
.drawer-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-top: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--border);
  font-size: 11px;
  color: var(--muted-foreground);
}
.toggle-more {
  color: var(--foreground);
  font-weight: 500;
  cursor: pointer;
}
.expiring-summary :is(button, a):focus-visible {
  outline: 2px solid var(--ring);
  outline-offset: 2px;
  border-radius: 6px;
}
@media (max-width: 768px) {
  .expiring-headings,
  .cell-group,
  .cell-arrow {
    display: none;
  }
  .expiring-row {
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 4px 10px;
    padding: 8px 4px;
  }
  .cell-node {
    grid-column: 1;
    grid-row: 1;
  }
  .cell-countdown {
    grid-column: 2;
    grid-row: 1;
  }
  .cell-date {
    grid-column: 1;
    grid-row: 2;
    text-align: left;
    font-size: 11px;
  }
  .cell-price {
    grid-column: 2;
    grid-row: 2;
    text-align: right;
    font-size: 11px;
  }
}
@media (max-width: 640px) {
  .expiring-summary:not(.is-standalone) {
    margin-bottom: 10px;
    padding-bottom: 10px;
  }
  .expiring-summary.is-standalone {
    padding: 12px 14px;
  }
  .strip-main {
    flex-wrap: wrap;
    row-gap: 2px;
  }
  .strip-summary {
    flex-basis: 100%;
    padding-left: 16px;
  }
  .expiring-drawer {
    padding: 10px;
  }
  .drawer-controls {
    margin-left: 0;
  }
}
</style>
