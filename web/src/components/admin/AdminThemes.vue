<script setup lang="ts">
import { Icon } from '@iconify/vue'
import { onMounted, ref } from 'vue'
import { Button } from '@/components/ui/button'
import { getSharedApi } from '@/utils/api'

interface ThemeManifest {
  name: string | Record<string, string>
  short: string
  version: string
  description?: string | Record<string, string>
  author?: string | Record<string, string>
  configuration?: unknown
}

interface ThemeListing {
  active: string
  themes: ThemeManifest[]
}

const listing = ref<ThemeListing | null>(null)
const selectedFile = ref<File | null>(null)
const fileInputRef = ref<HTMLInputElement | null>(null)
const installExpanded = ref(false)
const trusted = ref(false)
const busy = ref(false)
const error = ref('')
const success = ref('')
const settingsDraft = ref('{}')

function localized(value: string | Record<string, string> | undefined): string {
  if (!value)
    return ''
  if (typeof value === 'string')
    return value
  return value['zh-CN'] || value.en || Object.values(value)[0] || ''
}

function themeSubtitle(theme: ThemeManifest): string {
  if (theme.short === 'emerald')
    return `内置默认主题 · ${theme.version}`
  return `已安装第三方主题 · ${theme.short} · ${theme.version}`
}

async function refresh(): Promise<void> {
  const response = await getSharedApi().get<{ data: ThemeListing }>('admin/theme/list')
  listing.value = response.data
  const publicSettings = await getSharedApi().getPublicSettings()
  settingsDraft.value = JSON.stringify(publicSettings.theme_settings ?? {}, null, 2)
}

async function action(task: () => Promise<void>, done: string): Promise<void> {
  busy.value = true
  error.value = ''
  success.value = ''
  try {
    await task()
    await refresh()
    success.value = done
  }
  catch (cause) {
    error.value = cause instanceof Error
      ? cause.message
      : String(cause)
  }
  finally {
    busy.value = false
  }
}

function chooseFile(event: Event): void {
  selectedFile.value = (event.target as HTMLInputElement).files?.[0] ?? null
}

async function install(): Promise<void> {
  if (!selectedFile.value || !trusted.value)
    return
  await action(async () => {
    await getSharedApi().postThemeZip('admin/theme/install', selectedFile.value!)
    selectedFile.value = null
    trusted.value = false
    if (fileInputRef.value)
      fileInputRef.value.value = ''
  }, '主题已安装，可在上方列表中启用。')
}

async function activate(short: string): Promise<void> {
  await action(async () => {
    await getSharedApi().post('admin/theme/set', { theme: short })
  }, short === 'emerald'
    ? '已恢复内置 Emerald 主题。'
    : '主题已启用，刷新首页即可查看。')
}

async function saveSettings(): Promise<void> {
  const short = listing.value?.active
  if (!short || short === 'emerald')
    return
  let value: unknown
  try {
    value = JSON.parse(settingsDraft.value)
  }
  catch {
    error.value = '主题设置必须是有效的 JSON 对象。'
    return
  }
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    error.value = '主题设置必须是 JSON 对象。'
    return
  }
  await action(async () => {
    await getSharedApi().post(`admin/theme/settings?theme=${encodeURIComponent(short)}`, value)
  }, '主题设置已保存。')
}

onMounted(() => void refresh().catch((cause) => {
  error.value = cause instanceof Error
    ? cause.message
    : String(cause)
}))
</script>

<template>
  <section class="space-y-4" aria-labelledby="themes-title">
    <div class="space-y-1">
      <h2 id="themes-title" class="text-lg font-semibold tracking-tight">
        主题管理
      </h2>
      <p class="text-sm text-muted-foreground">
        仅管理前台主题切换与受信任主题包安装，不改变后台样式；内置 Emerald 为默认主题。
      </p>
    </div>

    <p v-if="error" role="alert" class="rounded-xl border border-destructive/40 bg-card p-3 text-sm text-destructive">
      {{ error }}
    </p>
    <p v-if="success" role="status" class="rounded-xl border border-border/80 bg-card px-3.5 py-2.5 text-sm text-success">
      {{ success }}
    </p>

    <ul v-if="listing" aria-label="已安装主题列表" class="divide-y divide-border/70 overflow-hidden rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
      <li v-for="theme in listing.themes" :key="theme.short" class="flex flex-wrap items-center justify-between gap-3 px-4 py-3.5">
        <div class="min-w-0 flex-1 space-y-0.5">
          <h3 class="font-medium text-foreground">
            {{ localized(theme.name) }}
          </h3>
          <p class="text-xs text-muted-foreground">
            {{ themeSubtitle(theme) }}
          </p>
          <p v-if="theme.description" class="pt-1 text-xs text-muted-foreground">
            {{ localized(theme.description) }}
          </p>
        </div>
        <div class="shrink-0">
          <span
            v-if="listing.active === theme.short"
            class="inline-flex items-center gap-1.5 rounded-full bg-emerald-500/12 px-3 py-1 text-xs font-medium text-emerald-800 dark:bg-emerald-500/15 dark:text-emerald-300"
          >
            <span class="size-1.5 rounded-full bg-emerald-600 dark:bg-emerald-400" aria-hidden="true" />
            当前使用
          </span>
          <Button v-else variant="outline" class="min-h-11" :disabled="busy" @click="activate(theme.short)">
            启用主题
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
          <Button class="min-h-11" :disabled="busy || !selectedFile || !trusted" @click="install">
            {{ busy ? '正在处理…' : '安装主题' }}
          </Button>
        </div>
      </div>
    </div>

    <div v-if="listing && listing.active !== 'emerald'" class="space-y-3 rounded-xl border border-border/80 bg-card p-4 text-card-foreground shadow-2xs">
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
        <textarea v-model="settingsDraft" class="min-h-40 w-full rounded-md border border-input bg-background p-3 font-mono text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" spellcheck="false" :disabled="busy" />
      </label>
      <div class="flex justify-end">
        <Button class="min-h-11" :disabled="busy" @click="saveSettings">
          保存主题设置
        </Button>
      </div>
    </div>
  </section>
</template>
