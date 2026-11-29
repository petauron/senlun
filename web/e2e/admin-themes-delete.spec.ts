import { Buffer } from 'node:buffer'
import { expect, test } from '@playwright/test'
import { login, mutation } from './auth'

function crc32(data: Uint8Array): number {
  let crc = 0xFFFFFFFF
  for (const byte of data) {
    crc ^= byte
    for (let bit = 0; bit < 8; bit++) {
      crc = (crc & 1) !== 0
        ? (crc >>> 1) ^ 0xEDB88320
        : crc >>> 1
    }
  }
  return (crc ^ 0xFFFFFFFF) >>> 0
}

function buildSyntheticThemeZip(short: string, name: string): Buffer {
  const entries = [
    {
      name: 'komari-theme.json',
      data: Buffer.from(JSON.stringify({
        name,
        short,
        version: '1.0.0',
        description: `Synthetic package ${name}`,
        configuration: {
          type: 'managed',
          data: [
            {
              key: 'title',
              default: `Default ${name}`,
            },
          ],
        },
      }), 'utf8'),
    },
    {
      name: 'dist/index.html',
      data: Buffer.from(`<!doctype html><title>${name}</title><body>${name}</body>`, 'utf8'),
    },
  ]

  const localParts: Buffer[] = []
  const centralParts: Buffer[] = []
  let offset = 0

  for (const entry of entries) {
    const nameBytes = Buffer.from(entry.name, 'utf8')
    const checksum = crc32(entry.data)

    const local = Buffer.alloc(30)
    local.writeUInt32LE(0x04034B50, 0)
    local.writeUInt16LE(20, 4)
    local.writeUInt16LE(0, 6)
    local.writeUInt16LE(0, 8)
    local.writeUInt16LE(0, 10)
    local.writeUInt16LE(0, 12)
    local.writeUInt32LE(checksum, 14)
    local.writeUInt32LE(entry.data.length, 18)
    local.writeUInt32LE(entry.data.length, 22)
    local.writeUInt16LE(nameBytes.length, 26)
    local.writeUInt16LE(0, 28)
    localParts.push(local, nameBytes, entry.data)

    const central = Buffer.alloc(46)
    central.writeUInt32LE(0x02014B50, 0)
    central.writeUInt16LE((3 << 8) | 20, 4)
    central.writeUInt16LE(20, 6)
    central.writeUInt16LE(0, 8)
    central.writeUInt16LE(0, 10)
    central.writeUInt16LE(0, 12)
    central.writeUInt16LE(0, 14)
    central.writeUInt32LE(checksum, 16)
    central.writeUInt32LE(entry.data.length, 20)
    central.writeUInt32LE(entry.data.length, 24)
    central.writeUInt16LE(nameBytes.length, 28)
    central.writeUInt16LE(0, 30)
    central.writeUInt16LE(0, 32)
    central.writeUInt16LE(0, 34)
    central.writeUInt16LE(0, 36)
    central.writeUInt32LE((0o100644 << 16) >>> 0, 38)
    central.writeUInt32LE(offset, 42)
    centralParts.push(central, nameBytes)

    offset += local.length + nameBytes.length + entry.data.length
  }

  const centralDir = Buffer.concat(centralParts)
  const eocd = Buffer.alloc(22)
  eocd.writeUInt32LE(0x06054B50, 0)
  eocd.writeUInt16LE(0, 4)
  eocd.writeUInt16LE(0, 6)
  eocd.writeUInt16LE(entries.length, 8)
  eocd.writeUInt16LE(entries.length, 10)
  eocd.writeUInt32LE(centralDir.length, 12)
  eocd.writeUInt32LE(offset, 16)
  eocd.writeUInt16LE(0, 20)
  return Buffer.concat([...localParts, centralDir, eocd])
}

test('admin themes supports install, active protection, switch-then-delete with confirmation and cancel against real Service', async ({ page }, testInfo) => {
  await login(page, '/admin?section=themes')
  const suffix = testInfo.project.name.replace(/[^a-z0-9]/gi, '').toLowerCase()
  const short = `example-theme-${suffix}`
  const displayName = `Example Theme ${suffix}`

  try {
    const themeList = page.getByRole('list', { name: '已安装主题列表' })
    const emeraldRow = themeList.getByRole('listitem').filter({ hasText: 'Emerald' })
    await expect(emeraldRow).toBeVisible()
    await expect(emeraldRow).toContainText('内置默认主题受保护，不可删除。')
    await expect(emeraldRow.getByRole('button', { name: '删除主题' })).toHaveCount(0)

    // Install synthetic third-party theme through the existing folded ZIP + trust flow.
    await page.getByRole('button', { name: /安装主题包/ }).click()
    await page.locator('#theme-zip-input').setInputFiles({
      name: `${short}.zip`,
      mimeType: 'application/zip',
      buffer: buildSyntheticThemeZip(short, displayName),
    })
    await page.getByLabel('我信任该主题的发布者及其 JavaScript 代码').check()
    await page.getByRole('button', { name: '安装主题', exact: true }).click()
    await expect(page.getByRole('status').filter({ hasText: '主题已安装' })).toBeVisible()

    const themeRow = themeList.getByRole('listitem').filter({ hasText: displayName })
    await expect(themeRow).toBeVisible()
    await expect(themeRow.getByRole('button', { name: '启用主题', exact: true })).toBeVisible()
    await expect(themeRow.getByRole('button', { name: '删除主题', exact: true })).toBeVisible()

    // Activate the third-party theme and verify both active theme and built-in Emerald are protected.
    await themeRow.getByRole('button', { name: '启用主题', exact: true }).click()
    await expect(page.getByRole('status').filter({ hasText: '主题已启用' })).toBeVisible()
    await expect(themeRow).toContainText('当前使用')
    await expect(themeRow).toContainText('当前正在使用此主题，请先切换为其他主题后再删除。')
    await expect(themeRow.getByRole('button', { name: '删除主题' })).toHaveCount(0)
    await expect(emeraldRow.getByRole('button', { name: '启用主题', exact: true })).toBeVisible()
    await expect(emeraldRow.getByRole('button', { name: '删除主题' })).toHaveCount(0)

    // Save custom theme settings so real deletion verifies removing package + settings.json.
    await page.getByLabel('设置 JSON').fill(JSON.stringify({ title: 'Custom Before Delete' }, null, 2))
    await page.getByRole('button', { name: '保存主题设置', exact: true }).click()
    await expect(page.getByRole('status').filter({ hasText: '主题设置已保存' })).toBeVisible()

    // Switch back to Emerald; now the third-party theme becomes deletable.
    await emeraldRow.getByRole('button', { name: '启用主题', exact: true }).click()
    await expect(page.getByRole('status').filter({ hasText: '已恢复内置 Emerald 主题' })).toBeVisible()
    await expect(themeRow.getByRole('button', { name: '删除主题', exact: true })).toBeVisible()

    // Open confirmation dialog, verify explanation, and cancel without deleting.
    await themeRow.getByRole('button', { name: '删除主题', exact: true }).click()
    const dialog = page.getByRole('dialog', { name: '删除主题' })
    await expect(dialog).toBeVisible()
    await expect(dialog).toContainText(displayName)
    await expect(dialog).toContainText(short)
    await expect(dialog).toContainText('settings.json')
    await expect(dialog).toContainText('不会影响站点设置、节点监控数据')
    await dialog.getByRole('button', { name: '取消', exact: true }).click()
    await expect(dialog).toBeHidden()
    await expect(themeRow).toBeVisible()

    // Confirm deletion and verify feedback, list sync, and persistence across reload.
    await themeRow.getByRole('button', { name: '删除主题', exact: true }).click()
    const deleteResponse = page.waitForResponse(response => response.url().endsWith('/api/admin/theme/delete') && response.request().method() === 'POST')
    await dialog.getByRole('button', { name: '确认删除主题', exact: true }).click()
    expect((await deleteResponse).status()).toBe(200)
    await expect(dialog).toBeHidden()
    await expect(page.getByRole('status').filter({ hasText: `已删除主题「${displayName}」（${short}）` })).toBeVisible()
    await expect(themeRow).toHaveCount(0)

    await page.reload()
    await expect(themeList.getByRole('listitem').filter({ hasText: displayName })).toHaveCount(0)
    await expect(emeraldRow).toContainText('当前使用')
    await expect(emeraldRow.getByRole('button', { name: '删除主题' })).toHaveCount(0)
    expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0)
    await expect(page.locator('vite-error-overlay')).toHaveCount(0)
  }
  finally {
    await mutation(page.request, '/api/admin/theme/set', { theme: 'emerald' })
    await mutation(page.request, '/api/admin/theme/delete', { theme: short })
  }
})

test('admin themes handles definite conflict, uncertain 503/502 resync recovery, and post-delete refresh failure without horizontal overflow', async ({ page }) => {
  await login(page, '/admin')

  let active = 'example-active'
  let themes = [
    {
      name: 'Emerald',
      short: 'emerald',
      version: '0.6.0',
    },
    {
      name: 'Example Active',
      short: 'example-active',
      version: '1.0.0',
    },
    {
      name: 'Example Cleanup',
      short: 'example-cleanup',
      version: '1.0.0',
    },
    {
      name: 'Example Gateway',
      short: 'example-gateway',
      version: '1.0.0',
    },
  ]

  let deleteCalls = 0
  let cleanup503Once = true
  let gatewayConflictOnce = true
  let gateway502Once = true
  let failPostDeleteRefresh = false

  await page.route('**/api/admin/theme/list', async (route) => {
    if (failPostDeleteRefresh) {
      await route.fulfill({
        status: 503,
        json: {
          error: {
            message: 'Synthetic post-delete theme refresh failure',
          },
        },
      })
      return
    }
    await route.fulfill({
      json: {
        status: 'success',
        message: '',
        data: {
          active,
          themes,
        },
      },
    })
  })
  await page.route('**/api/public', route => route.fulfill({
    json: {
      status: 'success',
      message: '',
      data: {
        allow_cors: false,
        custom_body: '',
        custom_head: '',
        description: 'Synthetic',
        disable_password_login: false,
        oauth_enable: false,
        oauth_provider: null,
        ping_record_preserve_time: 168,
        private_site: true,
        record_enabled: true,
        record_preserve_time: 168,
        sitename: 'Senlun',
        theme: active,
        theme_settings: active === 'emerald'
          ? null
          : { title: 'Active Theme' },
      },
    },
  }))
  await page.route('**/api/admin/theme/set', async (route) => {
    const body = route.request().postDataJSON() as { theme: string }
    active = body.theme
    await route.fulfill({
      json: {
        status: 'success',
        message: '',
        data: { theme: active },
      },
    })
  })
  await page.route('**/api/admin/theme/delete', async (route) => {
    deleteCalls++
    const body = route.request().postDataJSON() as { theme: string }
    if (body.theme === 'example-cleanup' && cleanup503Once) {
      cleanup503Once = false
      // Simulate backend unpublishing package before recursive cleanup fails with structured 503.
      themes = themes.filter(item => item.short !== 'example-cleanup')
      await route.fulfill({
        status: 503,
        json: {
          error: {
            message: 'theme was removed from the installed list, but file cleanup did not finish; refresh the list',
          },
        },
      })
      return
    }
    if (body.theme === 'example-gateway' && gatewayConflictOnce) {
      gatewayConflictOnce = false
      await route.fulfill({
        status: 409,
        json: {
          error: {
            message: 'cannot delete the active theme; switch to another theme first',
          },
        },
      })
      return
    }
    if (body.theme === 'example-gateway' && gateway502Once) {
      gateway502Once = false
      // Simulate upstream 502 where theme still exists on disk.
      await route.fulfill({
        status: 502,
        json: {
          error: {
            message: 'Synthetic theme delete 502',
          },
        },
      })
      return
    }
    themes = themes.filter(item => item.short !== body.theme)
    if (body.theme === 'example-gateway')
      failPostDeleteRefresh = true
    await route.fulfill({
      json: {
        status: 'success',
        message: '',
        data: { theme: body.theme },
      },
    })
  })

  await page.goto('/admin?section=themes')
  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0)

  const themeList = page.getByRole('list', { name: '已安装主题列表' })
  const emeraldRow = themeList.getByRole('listitem').filter({ hasText: 'Emerald' })
  const activeRow = themeList.getByRole('listitem').filter({ hasText: 'Example Active' })
  const cleanupRow = themeList.getByRole('listitem').filter({ hasText: 'Example Cleanup' })
  const gatewayRow = themeList.getByRole('listitem').filter({ hasText: 'Example Gateway' })

  await expect(emeraldRow.getByRole('button', { name: '删除主题' })).toHaveCount(0)
  await expect(activeRow.getByRole('button', { name: '删除主题' })).toHaveCount(0)
  await expect(activeRow).toContainText('当前正在使用此主题，请先切换为其他主题后再删除。')

  const activateBox = await cleanupRow.getByRole('button', { name: '启用主题', exact: true }).boundingBox()
  const deleteBox = await cleanupRow.getByRole('button', { name: '删除主题', exact: true }).boundingBox()
  expect(activateBox!.height).toBeGreaterThanOrEqual(44)
  expect(deleteBox!.height).toBeGreaterThanOrEqual(44)

  // 1. Structured 503 after unpublish -> locks confirm, persists lock above list after cancel, read-only resync verifies removal without replaying POST.
  await cleanupRow.getByRole('button', { name: '删除主题', exact: true }).click()
  const dialog = page.getByRole('dialog', { name: '删除主题' })
  const confirmButton = dialog.getByRole('button', { name: '确认删除主题', exact: true })
  await confirmButton.click()
  await expect(dialog.getByRole('alert')).toContainText('file cleanup did not finish')
  await expect(confirmButton).toBeDisabled()
  expect(deleteCalls).toBe(1)

  await dialog.getByRole('button', { name: '取消', exact: true }).click()
  await expect(dialog).toBeHidden()
  await expect(cleanupRow.getByRole('button', { name: '删除主题', exact: true })).toBeDisabled()
  await expect(page.getByRole('alert').filter({ hasText: 'file cleanup did not finish' })).toBeVisible()

  await page.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect(page.getByRole('status').filter({ hasText: '已核实：主题「Example Cleanup」（example-cleanup）已从已安装列表移除。' })).toBeVisible()
  await expect(cleanupRow).toHaveCount(0)
  expect(deleteCalls).toBe(1)

  // 2. Definite 409 error displays server reason cleanly; subsequent 502 uncertain error resyncs in-dialog and confirms theme still present.
  await gatewayRow.getByRole('button', { name: '删除主题', exact: true }).click()
  await confirmButton.click()
  await expect(dialog.getByRole('alert')).toContainText('cannot delete the active theme')
  await expect(confirmButton).toBeEnabled()
  expect(deleteCalls).toBe(2)

  await confirmButton.click()
  await expect(dialog.getByRole('alert')).toContainText('Synthetic theme delete 502')
  await expect(confirmButton).toBeDisabled()
  expect(deleteCalls).toBe(3)

  await dialog.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect(dialog.getByRole('status')).toContainText('仍在列表中，可确认后再决定是否重试删除')
  await expect(confirmButton).toBeEnabled()
  expect(deleteCalls).toBe(3)

  // 3. Confirmed 200 delete + post-delete GET 503 immediately removes row and resyncs read-only without replaying POST.
  await confirmButton.click()
  await expect(dialog).toBeHidden()
  await expect(gatewayRow).toHaveCount(0)
  await expect(page.getByRole('alert').filter({ hasText: 'Synthetic post-delete theme refresh failure' })).toBeVisible()
  expect(deleteCalls).toBe(4)

  failPostDeleteRefresh = false
  await page.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect(page.getByRole('status').filter({ hasText: '已重新同步主题列表' })).toBeVisible()
  expect(deleteCalls).toBe(4)
  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0)
  await expect(page.locator('vite-error-overlay')).toHaveCount(0)
})

test('unrelated theme deletion and an uncertain settings save preserve the active draft', async ({ page }) => {
  await login(page, '/admin')

  const active = 'example-active'
  let publicTheme = active
  let themes = [
    { name: 'Example Active', short: active, version: '1.0.0' },
    { name: 'Constructor Theme', short: 'constructor', version: '1.0.0' },
  ]
  let saveCalls = 0
  const themeSettings = { title: 'Saved Theme' }
  const response = (data: unknown) => ({ status: 'success', message: '', data })

  await page.route('**/api/admin/theme/list', route => route.fulfill({
    json: response({ active, themes }),
  }))
  await page.route('**/api/public', route => route.fulfill({
    json: response({
      private_site: true,
      sitename: 'Senlun',
      theme: publicTheme,
      theme_settings: publicTheme === active
        ? themeSettings
        : { title: 'Other Theme' },
    }),
  }))
  await page.route('**/api/admin/theme/delete', async (route) => {
    const { theme } = route.request().postDataJSON()
    themes = themes.filter(item => item.short !== theme)
    await route.fulfill({
      json: response({ theme }),
    })
  })
  await page.route(/\/api\/admin\/theme\/settings\?/, async (route) => {
    saveCalls++
    expect(new URL(route.request().url()).searchParams.get('theme')).toBe(active)
    await route.fulfill({
      status: 502,
      json: {
        error: { message: 'Synthetic settings save uncertainty' },
      },
    })
  })

  await page.goto('/admin?section=themes')
  const input = page.getByLabel('设置 JSON')
  const saveButton = page.getByRole('button', { name: '保存主题设置' })
  const draft = JSON.stringify({ title: 'Unsaved Draft' }, null, 2)
  await expect(input).toHaveValue(JSON.stringify(themeSettings, null, 2))
  await input.fill(draft)

  const themeRow = page.getByRole('listitem').filter({ hasText: 'Constructor Theme' })
  await themeRow.getByRole('button', { name: '删除主题', exact: true }).click()
  const dialog = page.getByRole('dialog', { name: '删除主题' })
  await dialog.getByRole('button', { name: '确认删除主题' }).click()
  await expect(themeRow).toHaveCount(0)
  await expect(saveButton).toBeEnabled()
  await expect(input).toHaveValue(draft)

  publicTheme = 'example-other'
  await page.getByRole('button', { name: '刷新', exact: true }).click()
  await expect(page.getByRole('alert').filter({ hasText: '同步期间活动主题发生变化' })).toBeVisible()
  await expect(saveButton).toBeDisabled()
  await expect(input).toHaveValue(draft)

  publicTheme = active
  await page.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect(saveButton).toBeEnabled()
  await saveButton.click()
  await expect(page.getByRole('alert').filter({ hasText: 'Synthetic settings save uncertainty' })).toBeVisible()
  await page.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect(page.getByRole('status').filter({ hasText: '已保留当前输入' })).toBeVisible()
  await expect(input).toHaveValue(draft)
  expect(saveCalls).toBe(1)

  await page.getByRole('navigation', { name: '管理页面' }).getByRole('link', { name: '节点', exact: true }).click()
  const discard = page.getByRole('dialog', { name: '放弃未保存修改？' })
  await expect(discard).toBeVisible()
  await discard.getByRole('button', { name: '取消，继续编辑' }).click()
  await expect(input).toHaveValue(draft)
})
