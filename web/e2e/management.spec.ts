import type { Locator, Page } from '@playwright/test'
import type { TrafficCorrectionContext } from '../src/utils/trafficCorrection'
import { expect, test } from '@playwright/test'
import { nodeMetadata } from '../src/utils/admin'
import { login, loginViaUi, mutation, waitForNode } from './auth'
import { testPassword, testUsername } from './credentials.mjs'

test('private monitoring, setup lockout, administrator CSRF, and logout enforce the session boundary', async ({ page, request }, testInfo) => {
  const anonymous = await request.get('/api/auth/status')
  const status = await anonymous.json()
  await expect.poll(async () => (await (await request.get('/api/auth/status')).json()).initialized).toBe(true)
  expect(status.logged_in).toBe(false)
  expect((await request.get('/api/v1/nodes')).status()).toBe(401)
  await page.goto('/admin')
  await expect(page).toHaveURL(/\/login\?redirect=/)

  await loginViaUi(page, '/admin')
  await expect(page.getByRole('heading', { name: '管理 Senlun' })).toBeVisible()
  const screenshot = testInfo.outputPath('authenticated-admin.png')
  await page.screenshot({ path: screenshot, fullPage: true })
  await testInfo.attach('authenticated-admin', { path: screenshot, contentType: 'image/png' })
  const replay = await mutation(page.request, '/api/auth/setup', { username: testUsername, password: testPassword })
  expect(replay.status()).toBe(409)
  const state = await (await page.request.get('/api/admin/state')).json()
  const rejected = await page.request.post('/api/admin/settings', {
    headers: { Origin: 'http://127.0.0.1:18080' },
    data: state.settings,
  })
  expect(rejected.status()).toBe(403)
  await page.getByRole('button', { name: '退出登录' }).click()
  await expect(page).toHaveURL('/login')
  expect((await page.request.get('/api/admin/state')).status()).toBe(401)
  await expect(page.getByText('e2e-node', { exact: true })).toHaveCount(0)
})

test('direct admin navigation and re-login keep admin settings when public settings arrive late', async ({ page }) => {
  const monitoring: string[] = []
  page.on('request', (request) => {
    if (request.url().endsWith('/api/rpc2'))
      monitoring.push(request.postDataJSON()?.method)
  })
  let session = 1
  const siteName = () => `Admin snapshot ${session}`
  await page.route('**/api/admin/state', async (route) => {
    const response = await route.fetch()
    if (!response.ok()) {
      await route.fulfill({ response })
      return
    }
    const payload = await response.json()
    payload.settings.site_name = siteName()
    await route.fulfill({ response, json: payload })
  })
  let releasePublic: (() => void) | undefined
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.sitename = 'Superseded public name'
    payload.data.theme_settings = {
      ...payload.data.theme_settings,
      icpEnabled: true,
      icpNumber: `Public snapshot ${session}`,
    }
    await new Promise<void>((resolve) => {
      releasePublic = resolve
    })
    await route.fulfill({ response, json: payload })
  })
  async function finishPublicRead() {
    await expect(page.locator('#site-name')).toHaveValue(siteName())
    await expect.poll(() => Boolean(releasePublic)).toBe(true)
    releasePublic?.()
    // The footer only changes once the public response is applied to the store.
    await expect(page.getByRole('contentinfo').getByText(`Public snapshot ${session}`)).toBeVisible()
    await expect(page.getByRole('banner').getByRole('link', { name: `返回 ${siteName()} 首页` })).toBeVisible()
    releasePublic = undefined
  }
  try {
    await login(page, '/admin?section=site')
    await finishPublicRead()
    await page.context().clearCookies()
    await page.getByRole('button', { name: '刷新', exact: true }).click()
    await expect(page).toHaveURL(/\/login\?redirect=/)
    session++
    // Submit in the same document so Pinia still contains the previous public settings.
    await page.getByLabel('用户名', { exact: true }).fill(testUsername)
    await page.getByLabel('密码', { exact: true }).fill(testPassword)
    await page.getByRole('button', { name: '登录', exact: true }).click()
    await expect(page).toHaveURL('/admin?section=site')
    await finishPublicRead()
    expect(monitoring).toEqual([])
  }
  finally {
    releasePublic?.()
  }
})

test('public mode still hides hidden nodes and never exposes administrator writes', async ({ page, request }) => {
  await login(page, '/admin?section=site')
  const id = await waitForNode(page.request)
  const original = await (await page.request.get('/api/admin/state')).json()
  try {
    await page.getByLabel('私有站点：登录后才能查看监控数据').uncheck()
    await page.getByRole('button', { name: '保存设置' }).click()
    await expect(page.getByRole('status').filter({ hasText: '已保存' })).toBeVisible()
    expect((await request.get('/api/v1/nodes')).status()).toBe(200)

    await page.goto(`/admin?section=nodes&node=${id}`)
    if (await page.evaluate(() => innerWidth >= 1000))
      await page.getByRole('button', { name: '编辑节点' }).click()
    await page.getByLabel('从监控视图隐藏（管理列表保留）').check()
    await page.getByRole('button', { name: '保存节点' }).click()
    await expect(page.getByRole('status').filter({ hasText: '已保存' })).toBeVisible()
    const dashboard = await request.post('/api/rpc2', {
      data: {
        jsonrpc: '2.0',
        id: 1,
        method: 'common:getDashboard',
        params: {},
      },
    })
    expect(dashboard.ok()).toBe(true)
    expect((await dashboard.json()).result.clients).not.toHaveProperty(id)
    expect((await request.get(`/api/v1/nodes/${id}/probes?hours=24`)).status()).toBe(404)
    expect((await request.get('/api/admin/state')).status()).toBe(401)
    expect((await mutation(request, '/api/admin/settings', original.settings)).status()).toBe(401)
    await expect(page.getByText('此节点已从监控页面和探测历史中隐藏。取消隐藏并保存后可查看。')).toBeVisible()
  }
  finally {
    const node = nodeMetadata(original.nodes.find((item: { id: string }) => item.id === id))
    await mutation(page.request, `/api/admin/nodes/${id}`, node)
    await mutation(page.request, '/api/admin/settings', original.settings)
  }
})

test('administrator can save the peer latency interval', async ({ page }) => {
  await login(page, '/admin?section=site')
  const original = await (await page.request.get('/api/admin/state')).json()
  const interval = page.getByLabel('节点互测间隔（秒）')
  await expect(interval).toHaveValue('60')
  try {
    await interval.fill('90')
    await page.getByRole('button', { name: '保存设置' }).click()
    await expect(page.getByRole('status').filter({ hasText: '已保存' })).toBeVisible()
    const updated = await (await page.request.get('/api/admin/state')).json()
    expect(updated.settings.peer_probe_interval_seconds).toBe(90)
  }
  finally {
    await mutation(page.request, '/api/admin/settings', original.settings)
  }
})

test('administrator can switch the Emerald header to the bundled map', async ({ page }) => {
  await login(page, '/admin?section=site')
  const original = await (await page.request.get('/api/admin/state')).json()
  try {
    await page.getByLabel('首页头部展示模式').click()
    await page.getByRole('option', { name: '平面地图', exact: true }).click()
    await page.getByRole('button', { name: '保存设置' }).click()
    await expect(page.getByRole('status').filter({ hasText: '已保存' })).toBeVisible()
    const updated = await (await page.request.get('/api/admin/state')).json()
    expect(updated.settings.earth_view_mode).toBe('maps')
    await page.goto('/')
    if (await page.evaluate(() => innerWidth <= 640))
      await page.getByRole('button', { name: /地区流量/ }).click()
    if (await page.evaluate(() => innerWidth <= 640)) {
      await expect(page.getByTestId('earth-map').getByLabel('地区上下行速率')).toBeVisible()
      await expect(page.getByTestId('earth-map').locator('canvas')).toHaveCount(0)
    }
    else {
      await expect(page.getByTestId('earth-map').locator('canvas')).toBeVisible()
    }
  }
  finally {
    await mutation(page.request, '/api/admin/settings', original.settings)
  }
})

test('probe CRUD executes on the local Agent and exposes real result history', async ({ page }, testInfo) => {
  test.setTimeout(90_000)
  await login(page, '/admin?section=probes')
  const id = await waitForNode(page.request)
  await page.getByRole('button', { name: '刷新', exact: true }).first().click()
  const name = `e2e-health-${testInfo.project.name}-${testInfo.retry}`
  let taskId = ''
  try {
    await page.getByRole('button', { name: '新增任务' }).click()
    await page.getByLabel('名称', { exact: true }).fill(name)
    await page.getByLabel('显示顺序', { exact: true }).fill('-1')
    await page.getByRole('combobox', { name: '类型', exact: true }).click()
    await page.getByRole('option', { name: 'HTTP / HTTPS', exact: true }).click()
    await page.getByLabel('目标', { exact: true }).fill('http://127.0.0.1:18080/healthz')
    await page.getByLabel('间隔（秒）', { exact: true }).fill('5')
    await page.getByLabel('超时（秒）', { exact: true }).fill('2')
    await page.getByLabel('e2e-node', { exact: true }).check()
    const saved = page.waitForResponse(response => response.url().endsWith('/api/admin/probes') && response.request().method() === 'POST')
    await page.getByRole('button', { name: '保存任务' }).click()
    expect((await saved).ok()).toBe(true)
    const state = await (await page.request.get('/api/admin/state')).json()
    taskId = state.probes.find((task: { name: string }) => task.name === name).id
    expect(state.probes.find((task: { id: string }) => task.id === taskId).weight).toBe(-1)
    await expect(page.getByRole('listitem').filter({ hasText: name })).toBeVisible()
    await expect.poll(async () => {
      const response = await page.request.get(`/api/v1/nodes/${id}/probes?hours=1`)
      return (await response.json()).records.some((record: { task_id: string, success: boolean, latency_ms: number }) => record.task_id === taskId && record.success && record.latency_ms >= 0)
    }, { timeout: 60_000 }).toBe(true)
    await page.goto('/')
    const preview = page.getByLabel(/^最近 .+的平均延迟与探测结果，每格约 \d+ 分钟$/)
    await expect(preview).toContainText(name)
    await expect(preview).toContainText('ms')
    await expect(preview).toContainText('失败')
    const latencyPanel = page.getByRole('button', { name: `e2e-node ${name} 延迟` })
    const lossPanel = page.getByRole('button', { name: `e2e-node ${name} 失败率` })
    await expect(latencyPanel).toHaveAttribute('title', new RegExp(`${name} · 最近 1 小时平均延迟 \\d+ ms`))
    await expect(lossPanel).toHaveAttribute('title', new RegExp(`${name} · 最近 1 小时平均失败率 [\\d.]+%`))
    const latencySample = latencyPanel.locator('[data-slot="data-tooltip"]').last()
    await latencySample.scrollIntoViewIfNeeded()
    if (await page.evaluate(() => innerWidth > 640))
      await latencySample.hover()
    else
      await latencySample.dispatchEvent('pointerenter')
    const tooltipId = await latencySample.getAttribute('aria-describedby')
    expect(tooltipId).toBeTruthy()
    const latencyTooltip = page.locator(`[id="${tooltipId}"]`)
    await expect(latencyTooltip).toHaveAttribute('role', 'tooltip')
    await expect(latencyTooltip).toBeVisible()
    await expect(latencyTooltip).toHaveCSS('pointer-events', 'none')
    await expect(latencyTooltip).toHaveCSS('white-space', 'pre-wrap')
    expect((await latencyTooltip.textContent())?.trim()).toMatch(/^\d{2}:\d{2}:\d{2}\n\d+ ms$/)

    const handoff = await latencyPanel.evaluate(async (panel) => {
      const samples = panel.querySelectorAll('[data-slot="data-tooltip"]')
      const previous = samples.item(samples.length - 1)
      const next = samples.item(samples.length - 2)
      previous.dispatchEvent(new PointerEvent('pointerleave', { pointerType: 'mouse' }))
      // Check dismissal before another bar can close the previous tooltip through the group.
      await Promise.resolve()
      const previousId = previous.getAttribute('aria-describedby')
      next.dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'mouse' }))
      await Promise.resolve()
      return {
        previousId,
        nextId: next.getAttribute('aria-describedby'),
      }
    })
    expect(handoff.previousId).toBeNull()
    expect(handoff.nextId).toBeTruthy()
    const nextTooltip = page.locator(`[id="${handoff.nextId}"]`)
    await expect(latencyTooltip).toBeHidden()
    await expect(nextTooltip).toBeVisible()
    await page.keyboard.press('Escape')
    await expect(nextTooltip).toBeHidden()

    const lossSample = lossPanel.locator('[data-slot="data-tooltip"]').last()
    await lossSample.dispatchEvent('pointerenter', { pointerType: 'mouse' })
    const lossTooltip = await getAssociatedTooltip(lossSample, page)
    await expect(lossTooltip).toBeVisible()
    await expect(lossTooltip).toHaveCSS('white-space', 'pre-wrap')
    expect((await lossTooltip.textContent())?.trim()).toMatch(/^\d{2}:\d{2}:\d{2}\n\d+\.\d%$/)
    await page.keyboard.press('Escape')
    await expect(lossTooltip).toBeHidden()

    await latencyPanel.focus()
    await latencyPanel.press('Enter')
    await expect(page.getByRole('dialog', { name: 'e2e-node 延迟 / 失败率' })).toBeVisible()
    await page.keyboard.press('Escape')
    await lossPanel.click()
    await expect(page.getByRole('dialog', { name: 'e2e-node 延迟 / 失败率' })).toBeVisible()
    await page.keyboard.press('Escape')
    await page.getByRole('button', { name: '列表视图' }).click()
    const listProbe = page.getByRole('button', { name: 'e2e-node 延迟 / 失败率详情' })
    for (const metric of ['latency', 'loss']) {
      const carriers = listProbe.locator(`[data-probe-metric="${metric}"]`)
      await expect(carriers).toHaveCount(3)
      for (const carrier of await carriers.all())
        await expect(carrier.locator(':scope > *')).toHaveCount(10)
    }
    const listSample = listProbe.locator('[data-probe-metric="latency"] [data-slot="data-tooltip"]').last()
    await listSample.scrollIntoViewIfNeeded()
    await listSample.dispatchEvent('pointerenter', { pointerType: 'mouse' })
    const listTooltip = await getAssociatedTooltip(listSample, page)
    await expect(listTooltip).toBeVisible()
    await expect(listTooltip).toHaveCSS('pointer-events', 'none')
    const listDescriptionAfterLeave = await listSample.evaluate(async (sample) => {
      sample.dispatchEvent(new PointerEvent('pointerleave', { pointerType: 'mouse' }))
      await Promise.resolve()
      return sample.getAttribute('aria-describedby')
    })
    expect(listDescriptionAfterLeave).toBeNull()
    await listProbe.click()
    await expect(page.getByRole('dialog', { name: 'e2e-node 延迟 / 失败率' })).toBeVisible()
    await page.keyboard.press('Escape')
    await page.goto(`/instance/${id}`)
    await expect(page.getByRole('tablist', { name: '历史图表时间范围' }).getByRole('tab', { name: '1h', exact: true })).toHaveAttribute('data-state', 'active')
    const overview = page.getByRole('group', { name: `线路 ${name}`, exact: true })
    await expect(overview).toContainText(name)
    await expect(overview).toContainText('ms')
    await expect(page.getByText('延迟与失败率汇总', { exact: true })).toHaveCount(0)
    await page.goto('/admin?section=probes')
    const task = page.getByRole('listitem').filter({ hasText: name })
    await task.getByRole('button', { name: '编辑' }).click()
    await page.getByLabel('名称', { exact: true }).fill(`${name}-edited`)
    await page.getByRole('button', { name: '保存任务' }).click()
    await page.getByRole('listitem').filter({ hasText: `${name}-edited` }).getByRole('button', { name: '删除' }).click()
    await page.getByRole('dialog').getByRole('button', { name: '确认删除' }).click()
    await expect(page.getByRole('listitem').filter({ hasText: `${name}-edited` })).toHaveCount(0)
    taskId = ''
  }
  finally {
    if (taskId)
      await mutation(page.request, `/api/admin/probes/${taskId}/delete`)
  }
})

test('local traffic correction previews units, requires confirmation and preserves unrelated settings', async ({ page, request }) => {
  page.setDefaultTimeout(10_000)
  await login(page, '/admin?section=nodes')
  const id = await waitForNode(page.request)
  const path = `/api/admin/nodes/${id}/traffic-correction`
  const original = await (await page.request.get(path)).json() as TrafficCorrectionContext
  const metadata = (await (await page.request.get('/api/admin/state')).json()).nodes.find((node: { id: string }) => node.id === id)
  expect((await request.get(path)).status()).toBe(401)
  expect((await request.post(path, { data: {} })).status()).toBe(401)
  await page.goto(`/admin?section=nodes&node=${id}`)
  const errors: string[] = []
  let correctionApplied = false
  page.on('pageerror', error => errors.push(error.message))
  try {
    if (await page.evaluate(() => innerWidth < 1000))
      await page.getByRole('button', { name: /高级配置/ }).click()
    await page.getByRole('button', { name: '校正本周期本地流量', exact: true }).click()
    const dialog = page.getByRole('dialog')
    await expect(dialog.getByText(/最后采样/)).toBeVisible()
    await dialog.getByLabel('输入单位').click()
    await page.getByRole('option', { name: 'GB（1000³ 字节）', exact: true }).click()
    await dialog.getByLabel('目标上传已用量').fill('1')
    await dialog.getByLabel('目标下载已用量').fill('2')
    await dialog.getByLabel('校正原因').fill('Synthetic E2E correction')
    await dialog.getByRole('button', { name: '预览校正', exact: true }).click()
    await expect(dialog.getByRole('region', { name: '本地流量校正预览' })).toContainText('→ 1 GB')
    await dialog.getByRole('button', { name: '返回修改' }).click()
    await dialog.getByLabel('输入单位').click()
    await page.getByRole('option', { name: 'GiB（1024³ 字节）', exact: true }).click()
    await expect(dialog.getByLabel('目标上传已用量')).toHaveValue('0.931322574615478515625')
    await dialog.getByLabel('输入单位').click()
    await page.getByRole('option', { name: 'GB（1000³ 字节）', exact: true }).click()
    await expect(dialog.getByLabel('目标上传已用量')).toHaveValue('1')
    await dialog.getByRole('button', { name: '预览校正', exact: true }).click()
    const response = page.waitForResponse(result => result.url().endsWith(path) && result.request().method() === 'POST')
    await dialog.getByRole('button', { name: '确认校正本地流量' }).click()
    const applied = await response
    expect(applied.status()).toBe(200)
    correctionApplied = true
    const sent = applied.request().postDataJSON()
    expect(sent.used_up_bytes).toBe('1000000000')
    expect(sent.used_down_bytes).toBe('2000000000')
    expect((await mutation(page.request, path, sent)).status()).toBe(409)
    await expect(dialog).not.toBeVisible()
    await expect(page.getByRole('status').filter({ hasText: '已校正本周期本地流量' })).toBeVisible()
    const corrected = await (await page.request.get(path)).json() as TrafficCorrectionContext
    expect(BigInt(corrected.baseline.used_up_bytes)).toBeGreaterThanOrEqual(1000000000n)
    expect(BigInt(corrected.baseline.used_down_bytes)).toBeGreaterThanOrEqual(2000000000n)
    const updated = (await (await page.request.get('/api/admin/state')).json()).nodes.find((node: { id: string }) => node.id === id)
    expect(nodeMetadata(updated)).toEqual(nodeMetadata(metadata))
    expect(errors).toEqual([])
    await expect(page.locator('vite-error-overlay')).toHaveCount(0)
  }
  finally {
    if (correctionApplied) {
      const fresh = await (await page.request.get(path)).json() as TrafficCorrectionContext
      const restored = await mutation(page.request, path, {
        baseline: fresh.baseline,
        used_up_bytes: original.baseline.used_up_bytes,
        used_down_bytes: original.baseline.used_down_bytes,
        reason: 'Restore disposable E2E baseline',
      })
      expect(restored.status()).toBe(200)
    }
  }
})

test('local traffic correction shows readable approximate summaries with expandable exact bytes and preserves BigInt submission', async ({ page }) => {
  await login(page, '/admin?section=nodes')
  const id = await waitForNode(page.request)
  const submittedPayloads: Array<Record<string, unknown>> = []

  await page.route(`**/api/admin/nodes/${id}/traffic-correction`, async (route) => {
    if (route.request().method() === 'GET') {
      await route.fulfill({
        json: {
          node_id: id,
          name: 'e2e-node',
          baseline: {
            sample_id: 'synthetic-sample-1',
            cycle_start_ms: Date.UTC(2026, 10, 1, 0, 0, 0),
            used_up_bytes: '131642089473',
            used_down_bytes: '198234685442',
            audit_cursor: '0',
            traffic_limit_type: 'sum',
            traffic_reset_day: 1,
          },
          sampled_at_ms: Date.UTC(2026, 10, 28, 12, 0, 0),
          traffic_limit_bytes: '429496729600',
        },
      })
      return
    }
    submittedPayloads.push(route.request().postDataJSON())
    await route.fulfill({
      json: {
        ok: true,
      },
    })
  })

  await page.goto(`/admin?section=nodes&node=${id}`)
  if (await page.evaluate(() => innerWidth < 1000))
    await page.getByRole('button', { name: /高级配置/ }).click()
  await page.getByRole('button', { name: '校正本周期本地流量', exact: true }).click()
  const dialog = page.getByRole('dialog')
  await expect(dialog).toContainText('上传 约 122.60 GiB / 下载 约 184.62 GiB')
  await expect(dialog).toContainText('计费已用 约 307.22 GiB · 额度 400 GiB')
  await expect(dialog.getByText('131,642,089,473 B')).toBeHidden()
  await expect(dialog.getByLabel('目标上传已用量')).toHaveValue('122.601249695755541324615478515625')
  await expect(dialog.getByLabel('目标下载已用量')).toHaveValue('184.62043762393295764923095703125')

  await dialog.getByText('查看精确字节与采样基线', { exact: true }).click()
  await expect(dialog.getByText('上传：131,642,089,473 B（122.601249695755541324615478515625 GiB）')).toBeVisible()
  await expect(dialog.getByText('下载：198,234,685,442 B（184.62043762393295764923095703125 GiB）')).toBeVisible()
  await expect(dialog.getByText('计费已用：329,876,774,915 B（307.221687319688498973846435546875 GiB）')).toBeVisible()
  await expect(dialog.getByText(/采样基线：2026-11-28 12:00:00 UTC/)).toBeVisible()
  await dialog.getByText('查看精确字节与采样基线', { exact: true }).click()
  await expect(dialog.getByText('131,642,089,473 B')).toBeHidden()

  await dialog.getByLabel('目标上传已用量').fill('130')
  await dialog.getByLabel('校正原因').fill('Synthetic approximate summary check')
  await dialog.getByRole('button', { name: '预览校正', exact: true }).click()
  const preview = dialog.getByRole('region', { name: '本地流量校正预览' })
  await expect(preview).toContainText('上传：约 122.60 GiB → 130 GiB')
  await expect(preview).toContainText('计费已用：约 307.22 GiB → 约 314.62 GiB')
  await preview.getByText('查看精确字节变更（实际提交值）', { exact: true }).click()
  await expect(preview).toContainText('139,586,437,120 B')
  await expect(preview).toContainText('337,821,122,562 B')

  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0)
  await dialog.getByRole('button', { name: '确认校正本地流量' }).click()
  await expect(dialog).toBeHidden()
  expect(submittedPayloads).toHaveLength(1)
  expect(submittedPayloads[0]!.used_up_bytes).toBe('139586437120')
  expect(submittedPayloads[0]!.used_down_bytes).toBe('198234685442')
  await expect(page.locator('vite-error-overlay')).toHaveCount(0)
})

test('notification channels require an explicit opt-in and remain disabled when created', async ({ page }, testInfo) => {
  await login(page, '/admin?section=alerts')
  const name = `e2e-disabled-${testInfo.project.name}`
  let channelId = ''
  try {
    await page.getByRole('tab', { name: /通知渠道/ }).click()
    await page.getByRole('button', { name: '新增渠道' }).click()
    const enabled = page.getByLabel('启用渠道并允许发送上述告警信息')
    await expect(enabled).not.toBeChecked()
    await page.getByLabel('渠道名称', { exact: true }).fill(name)
    await page.getByLabel('Webhook URL', { exact: true }).fill('https://example.invalid/senlun-e2e')
    await page.getByRole('button', { name: '保存渠道' }).click()
    await expect(page.getByRole('listitem').filter({ hasText: name })).toBeVisible()
    const state = await (await page.request.get('/api/admin/state')).json()
    const channel = state.channels.find((item: { name: string }) => item.name === name)
    channelId = channel.id
    expect(channel.enabled).toBe(false)
    await page.getByRole('listitem').filter({ hasText: name }).getByRole('button', { name: '删除' }).click()
    await page.getByRole('dialog').getByRole('button', { name: '确认删除' }).click()
    await expect(page.getByRole('listitem').filter({ hasText: name })).toHaveCount(0)
    channelId = ''
  }
  finally {
    if (channelId)
      await mutation(page.request, `/api/admin/channels/${channelId}/delete`)
  }
})

test('DataTooltip portals above overflow containers, supports pointer bridge hover, Escape, keyboard, and touch', async ({ page }) => {
  await login(page)
  const cardLink = page.getByRole('link', { name: '查看 e2e-node 节点详情' })
  await expect(cardLink).toBeVisible({ timeout: 20_000 })

  const themeButton = page.getByRole('banner').getByRole('button', { name: /^(?:自动|浅色|深色)主题$/ })
  const headerTooltip = await getAssociatedTooltip(themeButton, page)
  await expect(headerTooltip).toHaveAttribute('role', 'tooltip')
  await expect(headerTooltip).toBeHidden()
  await themeButton.focus()
  await expect(headerTooltip).toBeVisible()
  await expect(headerTooltip).toContainText('主题')
  await page.keyboard.press('Escape')
  await expect(headerTooltip).toBeHidden()
  await expect(themeButton).toBeFocused()

  const footerLink = page.getByRole('contentinfo').getByRole('link', { name: 'Senlun', exact: true })
  await expect(footerLink).toHaveAttribute('href', 'https://github.com/petauron/senlun')
  await expect(footerLink).toHaveAttribute('aria-describedby', /.+/)
  const footerTooltipId = await footerLink.getAttribute('aria-describedby')
  await expect(page.locator(`[id="${footerTooltipId}"]`)).toHaveAttribute('role', 'tooltip')

  const card = page.getByTestId('node-card').filter({ has: cardLink })
  const trafficTrigger = card.locator('[data-slot="data-tooltip"][role="group"]').first()
  const trafficTooltipId = await trafficTrigger.getAttribute('aria-describedby')
  expect(trafficTooltipId).toBeTruthy()
  const trafficTooltip = page.locator(`[id="${trafficTooltipId}"]`)
  await trafficTrigger.focus()
  await expect(trafficTooltip).toBeVisible()
  expect(await trafficTooltip.evaluate(el => el.parentElement === document.body)).toBe(true)
  expect(await trafficTooltip.evaluate(el => Number(getComputedStyle(el).zIndex))).toBeLessThan(50)

  const viewport = page.viewportSize()
  expect(viewport).not.toBeNull()
  const focusedBox = await trafficTooltip.boundingBox()
  expect(focusedBox).not.toBeNull()
  if (focusedBox && viewport) {
    expect(focusedBox.x).toBeGreaterThanOrEqual(0)
    expect(focusedBox.y).toBeGreaterThanOrEqual(0)
    expect(focusedBox.x + focusedBox.width).toBeLessThanOrEqual(viewport.width)
    expect(focusedBox.y + focusedBox.height).toBeLessThanOrEqual(viewport.height)
  }

  await page.keyboard.press('Escape')
  await expect(trafficTooltip).toBeHidden()
  await expect(trafficTrigger).toBeFocused()
  await trafficTrigger.evaluate(el => (el as HTMLElement).blur())

  // Scrolling a focused trigger completely outside the viewport hides the floating tooltip while preserving its description node.
  await trafficTrigger.focus()
  await expect(trafficTooltip).toBeVisible()
  try {
    await page.evaluate(() => {
      document.body.style.paddingBottom = '2000px'
    })
    const scrollTargetY = await trafficTrigger.evaluate(el => Math.ceil(el.getBoundingClientRect().bottom + window.scrollY + 120))
    await page.evaluate(y => window.scrollTo(0, y), scrollTargetY)
    await expect(trafficTooltip).toBeHidden()
    await expect(trafficTrigger).toHaveAttribute('aria-describedby', String(trafficTooltipId))
    await expect(trafficTooltip).toHaveCount(1)
    await page.evaluate(() => window.scrollTo(0, 0))
    await expect(trafficTooltip).toBeVisible()
  }
  finally {
    await page.evaluate(() => {
      document.body.style.paddingBottom = ''
      window.scrollTo(0, 0)
    })
  }
  await page.keyboard.press('Escape')
  await expect(trafficTooltip).toBeHidden()
  await trafficTrigger.evaluate(el => (el as HTMLElement).blur())

  const compact = await page.evaluate(() => innerWidth <= 640)
  if (!compact) {
    await trafficTrigger.hover()
    await expect(trafficTooltip).toBeVisible()
    const placement = await trafficTooltip.getAttribute('data-placement')
    const tooltipBox = await trafficTooltip.boundingBox()
    expect(tooltipBox).not.toBeNull()
    if (tooltipBox) {
      const gapX = tooltipBox.x + tooltipBox.width / 2
      const gapY = placement === 'bottom'
        ? tooltipBox.y - 4
        : tooltipBox.y + tooltipBox.height + 4
      await page.mouse.move(gapX, gapY)
      await page.waitForTimeout(250)
      await expect(trafficTooltip).toBeVisible()

      await page.mouse.move(tooltipBox.x + tooltipBox.width / 2, tooltipBox.y + tooltipBox.height / 2)
      await page.waitForTimeout(180)
      await expect(trafficTooltip).toBeVisible()

      await trafficTooltip.click()
      await expect(page).toHaveURL('/')
      await page.keyboard.press('Escape')
      await expect(trafficTooltip).toBeHidden()
    }

    // Hover -> leave -> focus before close timer expires -> blur must still close cleanly.
    await trafficTrigger.hover()
    await expect(trafficTooltip).toBeVisible()
    await page.mouse.move(8, 8)
    await trafficTrigger.focus()
    await page.waitForTimeout(180)
    await expect(trafficTooltip).toBeVisible()
    await trafficTrigger.evaluate(el => (el as HTMLElement).blur())
    await expect(trafficTooltip).toBeHidden()
  }
  else {
    await page.getByRole('button', { name: /资源与费用/ }).click()
    const cumulativeButton = page.getByRole('button', { name: /累计流量/ })
    const cumulativeTooltipId = await cumulativeButton.getAttribute('aria-describedby')
    expect(cumulativeTooltipId).toBeTruthy()
    const cumulativeTooltip = page.locator(`[id="${cumulativeTooltipId}"]`)
    await cumulativeButton.tap()
    await expect(cumulativeTooltip).toBeVisible()
    const mobileBox = await cumulativeTooltip.boundingBox()
    expect(mobileBox).not.toBeNull()
    if (mobileBox && viewport) {
      expect(mobileBox.x).toBeGreaterThanOrEqual(0)
      expect(mobileBox.x + mobileBox.width).toBeLessThanOrEqual(viewport.width)
    }
    await expect(page).toHaveURL('/')
    await page.getByText('在线节点', { exact: true }).tap()
    await expect(cumulativeTooltip).toBeHidden()
  }

  await card.getByRole('button', { name: /^e2e-node .+ 延迟$/ }).first().click()
  const dialog = page.getByRole('dialog', { name: /e2e-node 延迟/ })
  await expect(dialog).toBeVisible()
  expect(await dialog.evaluate(el => Number(getComputedStyle(el).zIndex))).toBeGreaterThanOrEqual(50)
  await expect(trafficTooltip).toBeHidden()
  await page.keyboard.press('Escape')
  await expect(dialog).toBeHidden()
})

async function getAssociatedTooltip(trigger: Locator, page: Page): Promise<Locator> {
  const tooltipId = await trigger.getAttribute('aria-describedby')
  expect(tooltipId).toBeTruthy()
  return page.locator(`[id="${tooltipId}"]`)
}

async function assertHeaderButtonUnobstructed(button: Locator): Promise<void> {
  const hits = await button.evaluate((el) => {
    const rect = el.getBoundingClientRect()
    const style = getComputedStyle(el)
    const insetLeft = Math.min(rect.width / 3, Math.ceil(Number.parseFloat(style.borderBottomLeftRadius) || 0) + 1)
    const insetRight = Math.min(rect.width / 3, Math.ceil(Number.parseFloat(style.borderBottomRightRadius) || 0) + 1)
    const points = [
      { label: 'top-center', x: rect.left + rect.width / 2, y: rect.top + 1 },
      { label: 'center', x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 },
      { label: 'bottom-left', x: rect.left + insetLeft, y: rect.bottom - 1 },
      { label: 'bottom-center', x: rect.left + rect.width / 2, y: rect.bottom - 1 },
      { label: 'bottom-right', x: rect.right - insetRight, y: rect.bottom - 1 },
    ]
    return points.map((point) => {
      const hit = document.elementFromPoint(point.x, point.y)
      return {
        label: point.label,
        insideButton: Boolean(hit && el.contains(hit)),
        hitSlot: hit?.getAttribute('data-slot') ?? null,
        hitTag: hit?.tagName ?? null,
      }
    })
  })

  for (const hit of hits) {
    expect(hit.insideButton, `${hit.label} hit ${hit.hitTag} (${hit.hitSlot})`).toBe(true)
    expect(hit.hitSlot).not.toBe('data-tooltip-content')
  }
}

async function clickHeaderButtonBottomEdge(button: Locator, page: Page): Promise<void> {
  const target = await button.evaluate((el) => {
    const rect = el.getBoundingClientRect()
    const x = rect.left + rect.width / 2
    const y = rect.bottom - 1
    const hit = document.elementFromPoint(x, y)
    return {
      x,
      y,
      insideButton: Boolean(hit && el.contains(hit)),
      hitSlot: hit?.getAttribute('data-slot') ?? null,
      hitTag: hit?.tagName ?? null,
    }
  })

  expect(target.insideButton, `bottom-edge click target hit ${target.hitTag} (${target.hitSlot})`).toBe(true)
  expect(target.hitSlot).not.toBe('data-tooltip-content')
  await page.mouse.click(target.x, target.y)
}

async function assertTooltipBelowButtons(tooltip: Locator, buttons: Locator[], page: Page): Promise<void> {
  await expect(tooltip).toBeVisible()
  await expect(tooltip).toHaveAttribute('data-placement', 'bottom')
  const viewport = page.viewportSize()
  expect(viewport).not.toBeNull()
  const tooltipBox = await tooltip.boundingBox()
  expect(tooltipBox).not.toBeNull()
  if (!tooltipBox || !viewport)
    return

  expect(tooltipBox.x).toBeGreaterThanOrEqual(0)
  expect(tooltipBox.y).toBeGreaterThanOrEqual(0)
  expect(tooltipBox.x + tooltipBox.width).toBeLessThanOrEqual(viewport.width)
  expect(tooltipBox.y + tooltipBox.height).toBeLessThanOrEqual(viewport.height)

  for (const button of buttons) {
    const buttonBox = await button.boundingBox()
    expect(buttonBox).not.toBeNull()
    if (buttonBox)
      expect(tooltipBox.y).toBeGreaterThanOrEqual(buttonBox.y + buttonBox.height)
  }
}

test('header action tooltips open below buttons without intercepting adjacent controls on desktop, narrow, keyboard, and touch', async ({ page }) => {
  await login(page)
  const cardLink = page.getByRole('link', { name: '查看 e2e-node 节点详情' })
  await expect(cardLink).toBeVisible({ timeout: 20_000 })

  const banner = page.getByRole('banner')
  const homeLink = banner.getByRole('link', { name: /返回 .* 首页/ })
  const themeButton = banner.getByRole('button', { name: /^(?:自动|浅色|深色)主题$/ })
  const adminButton = banner.getByRole('button', { name: '后台管理', exact: true })
  const headerButtons = [themeButton, adminButton]

  const themeTooltip = await getAssociatedTooltip(themeButton, page)
  const adminTooltip = await getAssociatedTooltip(adminButton, page)

  await expect(themeButton).toHaveAccessibleName('自动主题')

  // Keyboard Tab order, theme text updates, Escape dismissal, and unobstructed neighbors.
  await homeLink.focus()
  await page.keyboard.press('Tab')
  await expect(themeButton).toBeFocused()
  await assertTooltipBelowButtons(themeTooltip, headerButtons, page)
  await expect(themeTooltip).toContainText('自动主题')
  await assertHeaderButtonUnobstructed(adminButton)

  await page.keyboard.press('Enter')
  await expect(themeButton).toHaveAccessibleName('浅色主题')
  await expect(themeTooltip).toContainText('浅色主题')
  await assertTooltipBelowButtons(themeTooltip, headerButtons, page)
  await assertHeaderButtonUnobstructed(adminButton)

  await page.keyboard.press('Enter')
  await expect(themeButton).toHaveAccessibleName('深色主题')
  await expect(themeTooltip).toContainText('深色主题')
  await assertTooltipBelowButtons(themeTooltip, headerButtons, page)
  await assertHeaderButtonUnobstructed(adminButton)

  await page.keyboard.press('Escape')
  await expect(themeTooltip).toBeHidden()
  await expect(themeButton).toBeFocused()

  await page.keyboard.press('Tab')
  await expect(adminButton).toBeFocused()
  await assertTooltipBelowButtons(adminTooltip, headerButtons, page)
  await expect(adminTooltip).toContainText('后台管理')
  await assertHeaderButtonUnobstructed(themeButton)
  await page.keyboard.press('Escape')
  await expect(adminTooltip).toBeHidden()
  await expect(adminButton).toBeFocused()
  await adminButton.evaluate(el => (el as HTMLElement).blur())

  const compact = await page.evaluate(() => innerWidth <= 640)
  if (!compact) {
    // Hover theme button ("深色主题"): bridge stays enterable, adjacent buttons stay clickable at bottom-1px.
    await themeButton.hover()
    await assertTooltipBelowButtons(themeTooltip, headerButtons, page)
    await expect(themeTooltip).toContainText('深色主题')
    await assertHeaderButtonUnobstructed(adminButton)

    const themeBox = await themeButton.boundingBox()
    const themeTooltipBox = await themeTooltip.boundingBox()
    expect(themeBox).not.toBeNull()
    expect(themeTooltipBox).not.toBeNull()
    if (themeBox && themeTooltipBox) {
      await page.mouse.move(themeBox.x + themeBox.width / 2, themeTooltipBox.y - 4)
      await page.waitForTimeout(250)
      await expect(themeTooltip).toBeVisible()

      await page.mouse.move(themeTooltipBox.x + themeTooltipBox.width / 2, themeTooltipBox.y + themeTooltipBox.height / 2)
      await page.waitForTimeout(180)
      await expect(themeTooltip).toBeVisible()
    }

    await clickHeaderButtonBottomEdge(adminButton, page)
    await expect(page).toHaveURL('/admin')
    await homeLink.click()
    await expect(page).toHaveURL('/')
    await expect(cardLink).toBeVisible()

    // Narrow desktop viewport: right-edge clamped admin tooltip must not obscure theme button, and clicks work.
    const originalViewport = page.viewportSize()
    try {
      await page.setViewportSize({ width: 375, height: 667 })
      await adminButton.hover()
      await assertTooltipBelowButtons(adminTooltip, headerButtons, page)
      await assertHeaderButtonUnobstructed(themeButton)

      const adminBox = await adminButton.boundingBox()
      const adminTooltipBox = await adminTooltip.boundingBox()
      expect(adminBox).not.toBeNull()
      expect(adminTooltipBox).not.toBeNull()
      if (adminBox && adminTooltipBox) {
        await page.mouse.move(adminBox.x + adminBox.width / 2, adminTooltipBox.y - 4)
        await page.waitForTimeout(250)
        await expect(adminTooltip).toBeVisible()
      }

      await clickHeaderButtonBottomEdge(themeButton, page)
      await expect(themeButton).toHaveAccessibleName('自动主题')
      await assertTooltipBelowButtons(themeTooltip, headerButtons, page)
      await assertHeaderButtonUnobstructed(adminButton)

      await clickHeaderButtonBottomEdge(adminButton, page)
      await expect(page).toHaveURL(/\/admin/)
    }
    finally {
      if (originalViewport)
        await page.setViewportSize(originalViewport)
    }
  }
  else {
    // Touch single-tap: toggling theme and navigating to adjacent header actions each succeed on one tap.
    await themeButton.tap()
    await expect(themeButton).toHaveAccessibleName('自动主题')
    await assertTooltipBelowButtons(themeTooltip, headerButtons, page)
    await assertHeaderButtonUnobstructed(adminButton)

    await adminButton.tap()
    await expect(page).toHaveURL(/\/admin/)
  }
})

test('admin header keeps only the latest tooltip open and clears the refresh and logout buttons', async ({ page }, testInfo) => {
  await login(page, '/admin')

  const banner = page.getByRole('banner')
  const themeButton = banner.getByRole('button', { name: /^(?:自动|浅色|深色)主题$/ })
  const adminButton = banner.getByRole('button', { name: '后台管理', exact: true })
  const refresh = page.getByRole('button', { name: '刷新', exact: true })
  const logout = page.getByRole('button', { name: '退出登录', exact: true })
  const themeTooltip = await getAssociatedTooltip(themeButton, page)
  const adminTooltip = await getAssociatedTooltip(adminButton, page)
  const hasTouch = testInfo.project.use.hasTouch === true
  const widths = hasTouch
    ? [375]
    : [1280, 375]

  await expect(refresh).toBeEnabled()
  for (const width of widths) {
    await page.setViewportSize({ width, height: 812 })
    if (!hasTouch)
      await page.mouse.move(8, 8)

    await themeButton.focus()
    await expect(themeTooltip).toBeVisible()
    await expect(page.getByRole('tooltip')).toHaveCount(1)

    if (hasTouch) {
      await adminButton.tap()
    }
    else {
      await adminButton.hover()
      await expect(themeButton).toBeFocused()
    }

    await assertTooltipBelowButtons(adminTooltip, [themeButton, adminButton], page)
    await expect(themeTooltip).toBeHidden()
    await expect(page.getByRole('tooltip')).toHaveCount(1)

    const tooltip = await adminTooltip.boundingBox()
    for (const button of [refresh, logout]) {
      const target = await button.boundingBox()
      expect(tooltip).not.toBeNull()
      expect(target).not.toBeNull()
      if (tooltip && target)
        expect(tooltip.y + tooltip.height).toBeLessThanOrEqual(target.y)
      await assertHeaderButtonUnobstructed(button)
    }

    await page.keyboard.press('Escape')
    await expect(page.getByRole('tooltip')).toHaveCount(0)
    await banner.getByRole('link', { name: /返回 .* 首页/ }).focus()
  }
})
