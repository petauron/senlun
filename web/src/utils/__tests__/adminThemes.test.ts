import type { ThemeListing, ThemeManifest } from '../adminThemes'
import { describe, expect, it } from 'vitest'
import {
  canDeleteTheme,
  isActiveTheme,
  isBuiltinTheme,
  isUncertainThemeDeleteError,
  localizedThemeValue,
  themeDeleteBlockedReason,
  themeDisplayName,
  themeProtectionNote,
  themeSubtitle,
  verifyThemeDeleteResync,
} from '../adminThemes'
import { ApiError } from '../api'

function makeTheme(short: string, name: ThemeManifest['name'] = short, version = '1.0.0'): ThemeManifest {
  return {
    name,
    short,
    version,
  }
}

describe('admin theme helpers', () => {
  it('protects built-in emerald and active third-party themes while allowing deletion of inactive third-party themes', () => {
    const emerald = makeTheme('emerald', 'Emerald', '0.6.0')
    const emeraldUpper = makeTheme('Emerald', 'Emerald', '0.6.0')
    const alpha = makeTheme('example-alpha', { 'zh-CN': '示例主题 Alpha', 'en': 'Example Alpha' })
    const beta = makeTheme('example-beta', 'Example Beta')

    expect(isBuiltinTheme('emerald')).toBe(true)
    expect(isBuiltinTheme('Emerald')).toBe(true)
    expect(isBuiltinTheme('example-alpha')).toBe(false)

    // When emerald is active, emerald is protected and inactive third-party themes are deletable.
    expect(isActiveTheme(emerald, 'emerald')).toBe(true)
    expect(canDeleteTheme(emerald, 'emerald')).toBe(false)
    expect(canDeleteTheme(emeraldUpper, 'example-alpha')).toBe(false)
    expect(canDeleteTheme(alpha, 'emerald')).toBe(true)
    expect(canDeleteTheme(beta, 'emerald')).toBe(true)

    expect(themeProtectionNote(emerald, 'emerald')).toContain('内置默认主题受保护')
    expect(themeProtectionNote(emerald, 'example-alpha')).toContain('内置默认主题受保护')
    expect(themeProtectionNote(alpha, 'emerald')).toBe('')

    // When a third-party theme is active, it becomes protected until switched away.
    expect(isActiveTheme(alpha, 'example-alpha')).toBe(true)
    expect(isActiveTheme(alpha, 'EXAMPLE-ALPHA')).toBe(true)
    expect(canDeleteTheme(alpha, 'example-alpha')).toBe(false)
    expect(canDeleteTheme(beta, 'example-alpha')).toBe(true)
    expect(themeProtectionNote(alpha, 'example-alpha')).toContain('请先切换为其他主题后再删除')
    expect(themeProtectionNote(beta, 'example-alpha')).toBe('')
  })

  it('formats localized theme titles and subtitles cleanly', () => {
    expect(localizedThemeValue(undefined)).toBe('')
    expect(localizedThemeValue('Plain Name')).toBe('Plain Name')
    expect(localizedThemeValue({ 'zh-CN': '中文名', 'en': 'English Name' })).toBe('中文名')
    expect(localizedThemeValue({ en: 'English Only' })).toBe('English Only')
    expect(themeDisplayName(makeTheme('example-theme', ''))).toBe('example-theme')
    expect(themeSubtitle(makeTheme('emerald', 'Emerald', '0.6.0'))).toBe('内置默认主题 · 0.6.0')
    expect(themeSubtitle(makeTheme('example-theme', 'Example', '1.2.0'))).toBe('已安装第三方主题 · example-theme · 1.2.0')
  })

  it('evaluates live dialog deletion blockers against the latest synced listing', () => {
    const listing: ThemeListing = {
      active: 'example-alpha',
      themes: [
        makeTheme('emerald', 'Emerald', '0.6.0'),
        makeTheme('example-alpha', 'Example Alpha', '1.0.0'),
        makeTheme('example-beta', 'Example Beta', '1.0.0'),
      ],
    }

    expect(themeDeleteBlockedReason('example-beta', null)).toBe('')
    expect(themeDeleteBlockedReason('emerald', listing)).toContain('内置 Emerald')
    expect(themeDeleteBlockedReason('example-alpha', listing)).toContain('当前正在使用中')
    expect(themeDeleteBlockedReason('missing-theme', listing)).toContain('已不存在')
    expect(themeDeleteBlockedReason('example-beta', listing)).toBe('')
  })

  it('classifies uncertain theme delete failures including structured 503 cleanup errors', () => {
    expect(isUncertainThemeDeleteError(new ApiError('API request timed out'))).toBe(true)
    expect(isUncertainThemeDeleteError(new ApiError('Bad Gateway', 502))).toBe(true)
    expect(isUncertainThemeDeleteError(new ApiError('theme was removed from the installed list, but file cleanup did not finish; refresh the list', 503))).toBe(true)
    expect(isUncertainThemeDeleteError(new ApiError('Gateway Timeout', 504))).toBe(true)
    expect(isUncertainThemeDeleteError(new TypeError('network down'))).toBe(true)

    expect(isUncertainThemeDeleteError(new ApiError('built-in emerald theme cannot be deleted', 400))).toBe(false)
    expect(isUncertainThemeDeleteError(new ApiError('CSRF token mismatch', 403))).toBe(false)
    expect(isUncertainThemeDeleteError(new ApiError('theme not installed', 404))).toBe(false)
    expect(isUncertainThemeDeleteError(new ApiError('cannot delete the active theme; switch to another theme first', 409))).toBe(false)
    expect(isUncertainThemeDeleteError(new ApiError('Internal error', 500))).toBe(false)
  })

  it('verifies post-resync theme delete status accurately', () => {
    expect(verifyThemeDeleteResync('example-beta', 'Example Beta', null)).toBeNull()

    const afterDelete: ThemeListing = {
      active: 'emerald',
      themes: [
        makeTheme('emerald', 'Emerald', '0.6.0'),
      ],
    }
    expect(verifyThemeDeleteResync('example-beta', 'Example Beta', afterDelete)).toEqual({
      deleted: true,
      stillActive: false,
      message: '已核实：主题「Example Beta」（example-beta）已从已安装列表移除。',
    })

    const stillInactive: ThemeListing = {
      active: 'emerald',
      themes: [
        makeTheme('emerald', 'Emerald', '0.6.0'),
        makeTheme('example-beta', 'Example Beta', '1.0.0'),
      ],
    }
    expect(verifyThemeDeleteResync('example-beta', 'Example Beta', stillInactive)).toEqual({
      deleted: false,
      stillActive: false,
      message: '已核对最新状态：主题「Example Beta」（example-beta）仍在列表中，可确认后再决定是否重试删除。',
    })

    const becameActive: ThemeListing = {
      active: 'example-beta',
      themes: [
        makeTheme('emerald', 'Emerald', '0.6.0'),
        makeTheme('example-beta', 'Example Beta', '1.0.0'),
      ],
    }
    expect(verifyThemeDeleteResync('example-beta', 'Example Beta', becameActive)).toEqual({
      deleted: false,
      stillActive: true,
      message: '已核对最新状态：主题「Example Beta」（example-beta）当前处于使用状态，请先切换主题后再删除。',
    })
  })
})
