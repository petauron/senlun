import { isUncertainWriteError } from '@/composables/useAdminAction'
import { ApiError } from '@/utils/api'

export interface ThemeManifest {
  name: string | Record<string, string>
  short: string
  version: string
  description?: string | Record<string, string>
  author?: string | Record<string, string>
  configuration?: unknown
}

export interface ThemeListing {
  active: string
  themes: ThemeManifest[]
}

export interface ThemeDeleteVerification {
  deleted: boolean
  stillActive: boolean
  message: string
}

export interface ThemeSettingsBaseline {
  theme: string
  value: Record<string, unknown>
}

export type ParsedThemeSettings
  = | { ok: true, value: Record<string, unknown> }
    | { ok: false, error: string }

export function isBuiltinTheme(short: string): boolean {
  return short.toLowerCase() === 'emerald'
}

export function isActiveTheme(theme: Pick<ThemeManifest, 'short'>, active: string): boolean {
  return active.toLowerCase() === theme.short.toLowerCase()
}

export function canDeleteTheme(theme: Pick<ThemeManifest, 'short'>, active: string): boolean {
  return !isBuiltinTheme(theme.short) && !isActiveTheme(theme, active)
}

export function localizedThemeValue(value: string | Record<string, string> | undefined): string {
  if (!value)
    return ''
  if (typeof value === 'string')
    return value
  return value['zh-CN'] || value.en || Object.values(value)[0] || ''
}

export function themeDisplayName(theme: Pick<ThemeManifest, 'name' | 'short'>): string {
  return localizedThemeValue(theme.name) || theme.short
}

export function themeSubtitle(theme: Pick<ThemeManifest, 'short' | 'version'>): string {
  if (isBuiltinTheme(theme.short))
    return `内置默认主题 · ${theme.version}`
  return `已安装第三方主题 · ${theme.short} · ${theme.version}`
}

export function themeProtectionNote(theme: Pick<ThemeManifest, 'short'>, active: string): string {
  if (isBuiltinTheme(theme.short))
    return '内置默认主题受保护，不可删除。'
  if (isActiveTheme(theme, active))
    return '当前正在使用此主题，请先切换为其他主题后再删除。'
  return ''
}

export function themeDeleteBlockedReason(targetShort: string, listing: ThemeListing | null): string {
  if (!listing)
    return ''
  if (isBuiltinTheme(targetShort))
    return '内置 Emerald 主题受保护，不可删除。'
  const live = listing.themes.find(item => item.short === targetShort)
  if (!live)
    return `主题「${targetShort}」在最新同步中已不存在，本次确认已失效。`
  if (isActiveTheme(live, listing.active))
    return `主题「${themeDisplayName(live)}」当前正在使用中，请先切换为其他主题后再删除。`
  return ''
}

export function isUncertainThemeDeleteError(cause: unknown): boolean {
  // Backend theme deletion unpublishes the package directory before recursive cleanup and audit persistence, which can return structured 503.
  return isUncertainWriteError(cause) || (cause instanceof ApiError && cause.statusCode === 503)
}

export function verifyThemeDeleteResync(
  short: string,
  name: string,
  listing: ThemeListing | null,
): ThemeDeleteVerification | null {
  if (!listing)
    return null
  const live = listing.themes.find(item => item.short === short)
  if (!live) {
    return {
      deleted: true,
      stillActive: false,
      message: `已核实：主题「${name}」（${short}）已从已安装列表移除。`,
    }
  }
  if (isActiveTheme(live, listing.active)) {
    return {
      deleted: false,
      stillActive: true,
      message: `已核对最新状态：主题「${name}」（${short}）当前处于使用状态，请先切换主题后再删除。`,
    }
  }
  return {
    deleted: false,
    stillActive: false,
    message: `已核对最新状态：主题「${name}」（${short}）仍在列表中，可确认后再决定是否重试删除。`,
  }
}

export function sameJsonValue(a: unknown, b: unknown): boolean {
  if (a === b)
    return true
  if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object')
    return false
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length)
      return false
    return a.every((item, index) => sameJsonValue(item, b[index]))
  }
  const objA = a as Record<string, unknown>
  const objB = b as Record<string, unknown>
  const keysA = Object.keys(objA)
  const keysB = Object.keys(objB)
  if (keysA.length !== keysB.length)
    return false
  return keysA.every(key => Object.hasOwn(objB, key) && sameJsonValue(objA[key], objB[key]))
}

export function formatThemeSettingsJson(settings: Record<string, unknown> | null | undefined): string {
  return JSON.stringify(settings ?? {}, null, 2)
}

export function parseThemeSettingsJson(text: string): ParsedThemeSettings {
  let parsed: unknown
  try {
    parsed = JSON.parse(text)
  }
  catch {
    return {
      ok: false,
      error: '主题设置必须是有效的 JSON 对象。',
    }
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return {
      ok: false,
      error: '主题设置必须是 JSON 对象。',
    }
  }
  return {
    ok: true,
    value: parsed as Record<string, unknown>,
  }
}

export function isThemeSettingsDraftDirty(
  draftText: string,
  baseline: ThemeSettingsBaseline | null,
): boolean {
  if (!baseline)
    return false
  const parsed = parseThemeSettingsJson(draftText)
  if (!parsed.ok)
    return true
  return !sameJsonValue(parsed.value, baseline.value)
}
