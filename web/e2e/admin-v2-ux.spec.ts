import { expect, test } from '@playwright/test'
import { login, waitForNode } from './auth'

const EMPTY_PROBE_HISTORY = {
  tasks: [],
  records: [],
  chart: [],
  summary: [],
  chart_source_points: 0,
  chart_bucket_ms: 60_000,
  range_start_unix_ms: 0,
  range_end_unix_ms: 0,
}

test('admin layout split, retired nav cleanup, site range, and account security flows hold at 1000px and 375px', async ({ page }) => {
  await login(page, '/admin')
  await waitForNode(page.request)
  const initialState = await (await page.request.get('/api/admin/state')).json()
  const baseNode = initialState.nodes[0]
  const nodes = [
    {
      ...baseNode,
      id: '10000001-0000-0000-0000-000000000001',
      name: 'Edge SG 01',
      region: 'SG',
      group: 'Asia',
      weight: 30,
      hidden: false,
      disabled: false,
      tags: 'SG<gray>;V4<blue>;1G<violet>',
      public_remark: 'Initial SG remark',
      traffic_limit_bytes: 500 * 1024 ** 3,
      traffic_reset_day: 1,
      traffic_next_reset_unix_ms: Date.UTC(2026, 11, 1, 0, 0, 0),
    },
    {
      ...baseNode,
      id: '10000002-0000-0000-0000-000000000002',
      name: 'Core US 01',
      region: 'US',
      group: 'Americas',
      weight: 20,
      hidden: false,
      disabled: true,
      tags: '',
      public_remark: '',
      traffic_limit_bytes: 250 * 1024 ** 3,
      traffic_reset_day: 15,
      traffic_next_reset_unix_ms: Date.UTC(2026, 11, 15, 0, 0, 0),
    },
  ]
  let totpSetupCalls = 0

  await page.route('**/api/admin/state', async (route) => {
    await route.fulfill({
      json: {
        ...initialState,
        nodes,
        probes: [],
        alert_rules: [],
        channels: [],
        incidents: [],
        notification_failures: [],
      },
    })
  })
  await page.route('**/api/auth/totp/setup', async (route) => {
    totpSetupCalls++
    await route.fulfill({
      json: {
        secret: 'JBSWY3DPEHPK3PXP',
        otpauth_url: 'otpauth://totp/Senlun:admin?secret=JBSWY3DPEHPK3PXP&issuer=Senlun',
        expires_in: 600,
      },
    })
  })

  const originalViewport = page.viewportSize()
  const isDesktopProject = await page.evaluate(() => innerWidth >= 1000)
  const targetViewport = isDesktopProject
    ? { width: 1000, height: 800 }
    : { width: 375, height: 812 }

  async function expectZeroOverflow(): Promise<void> {
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
    expect(overflow).toBeLessThanOrEqual(0)
  }

  try {
    await page.setViewportSize(targetViewport)

    // 1. Nodes split at exact 1000px vs stacked mobile at 375px, plus retired nav tabs absent.
    await page.goto('/admin?section=nodes')
    const nav = page.getByRole('navigation', { name: '管理页面' })
    await expect(nav.getByRole('link', { name: '节点', exact: true })).toHaveAttribute('aria-current', 'page')
    await expect(nav.getByRole('link', { name: '外部流量', exact: true })).toHaveCount(0)
    await expect(nav.getByRole('link', { name: '主题', exact: true })).toHaveCount(0)
    await expectZeroOverflow()
    if (isDesktopProject) {
      const nodeList = page.getByRole('list', { name: '可管理节点' })
      const edgeHeading = page.getByRole('heading', { name: 'Edge SG 01', exact: true })
      await expect(nodeList).toBeVisible()
      await expect(edgeHeading).toBeVisible()
      const listBox = await nodeList.boundingBox()
      const summaryHeadingBox = await edgeHeading.boundingBox()
      expect(listBox).not.toBeNull()
      expect(summaryHeadingBox).not.toBeNull()
      expect(listBox!.x + listBox!.width).toBeLessThanOrEqual(summaryHeadingBox!.x)
    }
    else {
      await expect(page.getByRole('button', { name: '编辑节点' })).toHaveCount(0)
      await page.getByRole('button', { name: /Edge SG 01/ }).click()
      await expect(page.getByRole('button', { name: '返回节点列表' })).toBeVisible()
      await expectZeroOverflow()
    }

    // 2. Site settings show the Agent reporting interval range without overflow.
    await page.goto('/admin?section=site')
    await expect(page.getByText('范围 1–300 秒')).toBeVisible()
    await expectZeroOverflow()

    // 3. Account security: overview separates password and TOTP into isolated flows and restores keyboard focus on close.
    await page.goto('/admin?section=security')
    await expectZeroOverflow()
    await expect(page.getByRole('heading', { name: '登录密码', exact: true })).toBeVisible()
    await expect(page.getByRole('heading', { name: '两步验证（TOTP）', exact: true })).toBeVisible()
    await expect(page.getByLabel('当前密码')).toHaveCount(0)

    const passwordButton = page.getByRole('button', { name: '修改密码' })
    await passwordButton.click()
    await expect(page.getByRole('heading', { name: '修改登录密码', exact: true })).toBeFocused()
    await expect(page.getByLabel('当前密码')).toBeVisible()
    await expect(page.getByLabel('新密码')).toBeVisible()
    await expect(page.getByLabel('确认当前密码')).toHaveCount(0)
    await expect(page.getByText('会话影响提示')).toBeVisible()
    await page.getByRole('button', { name: '返回账号安全' }).click()
    await expect(passwordButton).toBeFocused()

    const totpButton = page.getByRole('button', { name: '设置两步验证' })
    await totpButton.click()
    await expect(page.getByRole('heading', { name: '设置两步验证', exact: true })).toBeFocused()
    await expect(page.getByText(/密钥不会发送给任何二维码服务/)).toBeVisible()
    await expect(page.getByText('会话影响提示')).toBeVisible()
    await page.getByLabel('确认当前密码').fill('synthetic-current-password')
    await page.getByRole('button', { name: '开始设置' }).click()
    await expect(page.getByLabel('身份验证器密钥')).toHaveValue('JBSWY3DPEHPK3PXP')
    expect(totpSetupCalls).toBe(1)
    await expect(page.getByLabel('六位验证码')).toBeVisible()
    await page.getByRole('button', { name: '取消设置' }).click()
    await expect(page.getByRole('heading', { name: '设置两步验证', exact: true })).toBeFocused()
    await page.getByRole('button', { name: '取消' }).click()
    await expect(totpButton).toBeFocused()
    await expectZeroOverflow()
    await expect(page.locator('vite-error-overlay')).toHaveCount(0)
  }
  finally {
    if (originalViewport)
      await page.setViewportSize(originalViewport)
  }
})

test('on-demand editors reveal offscreen trigger buttons on close and restore focus after read-only create resync without stealing focus across tabs', async ({ page }) => {
  await login(page, '/admin')
  await waitForNode(page.request)
  const initialState = await (await page.request.get('/api/admin/state')).json()
  const baseNode = initialState.nodes[0]
  const nodes = [
    {
      ...baseNode,
      id: '10000001-0000-0000-0000-000000000001',
      name: 'Edge SG 01',
      region: 'SG',
      group: 'Asia',
      hidden: false,
      disabled: false,
    },
  ]
  const probes: Array<Record<string, unknown>> = Array.from({ length: 18 }, (_, index) => ({
    id: `200000${String(index + 1).padStart(2, '0')}-0000-0000-0000-000000000001`,
    name: `Probe Task ${String(index + 1).padStart(2, '0')}`,
    weight: index,
    kind: 'tcp',
    target: 'example.com:443',
    interval_seconds: 60,
    timeout_seconds: 5,
    enabled: true,
    node_ids: ['10000001-0000-0000-0000-000000000001'],
  }))
  const rules: Array<Record<string, unknown>> = []
  const channels: Array<Record<string, unknown>> = []
  let probeSave502 = false
  let ruleSave502 = false
  let channelSave502 = false
  let holdNextStateGet = false
  let releaseHeldStateGet: (() => void) | null = null

  await page.route('**/api/v1/nodes/*/probes*', route => route.fulfill({
    json: EMPTY_PROBE_HISTORY,
  }))
  await page.route('**/api/admin/state', async (route) => {
    if (holdNextStateGet) {
      holdNextStateGet = false
      await new Promise<void>((resolve) => {
        releaseHeldStateGet = resolve
      })
    }
    await route.fulfill({
      json: {
        ...initialState,
        nodes,
        probes,
        alert_rules: rules,
        channels,
        incidents: [],
        notification_failures: [],
      },
    })
  })
  await page.route('**/api/admin/probes', async (route) => {
    const body = route.request().postDataJSON()
    probes.push(body)
    if (probeSave502) {
      probeSave502 = false
      await route.fulfill({
        status: 502,
        json: { error: 'Synthetic probe create 502' },
      })
      return
    }
    await route.fulfill({
      json: { ok: true },
    })
  })
  await page.route('**/api/admin/alert-rules', async (route) => {
    const body = route.request().postDataJSON()
    rules.push(body)
    if (ruleSave502) {
      ruleSave502 = false
      await route.fulfill({
        status: 502,
        json: { error: 'Synthetic rule create 502' },
      })
      return
    }
    await route.fulfill({
      json: { ok: true },
    })
  })
  await page.route('**/api/admin/channels', async (route) => {
    const body = route.request().postDataJSON()
    channels.push(body)
    if (channelSave502) {
      channelSave502 = false
      await route.fulfill({
        status: 502,
        json: { error: 'Synthetic channel create 502' },
      })
      return
    }
    await route.fulfill({
      json: { ok: true },
    })
  })

  // 1. Long probe list: opening top item scrolls down to editor; closing reveals focused trigger button back inside viewport.
  await page.goto('/admin?section=probes')
  const probeList = page.getByRole('list', { name: '探测任务列表' })
  const firstEditButton = probeList.getByRole('listitem').filter({ hasText: 'Probe Task 01' }).getByRole('button', { name: '编辑' })
  await firstEditButton.click()
  await expect(page.getByRole('heading', { name: '编辑探测任务', exact: true })).toBeFocused()
  await expect.poll(() => firstEditButton.evaluate(el => el.getBoundingClientRect().top)).toBeLessThan(0)

  await page.getByLabel('名称', { exact: true }).fill('Probe Task 01 Dirty')
  const cancelProbeButton = page.getByRole('button', { name: '取消编辑' })
  await cancelProbeButton.click()
  const discardDialog = page.getByRole('dialog', { name: '放弃未保存修改？' })
  await discardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
  await expect(cancelProbeButton).toBeFocused()
  await cancelProbeButton.click()
  await discardDialog.getByRole('button', { name: '放弃修改并切换' }).click()
  await expect(firstEditButton).toBeFocused()
  const revealedProbeBox = await firstEditButton.evaluate((el) => {
    const rect = el.getBoundingClientRect()
    return {
      top: rect.top,
      bottom: rect.bottom,
      viewportHeight: window.innerHeight,
    }
  })
  expect(revealedProbeBox.top).toBeGreaterThanOrEqual(0)
  expect(revealedProbeBox.bottom).toBeLessThanOrEqual(revealedProbeBox.viewportHeight)

  // 2. Probes POST 502 -> read-only GET resync confirms new task created & closes editor -> restores focus into viewport.
  const createProbeButton = page.getByRole('button', { name: '新增任务' })
  await createProbeButton.click()
  await page.getByLabel('名称', { exact: true }).fill('Resync Created Probe')
  await page.getByLabel('目标', { exact: true }).fill('example.com')
  await page.getByLabel('Edge SG 01', { exact: true }).check()
  probeSave502 = true
  await page.getByRole('button', { name: '保存任务' }).click()
  await expect(page.getByRole('alert').filter({ hasText: 'Synthetic probe create 502' })).toBeVisible()
  await page.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect(page.getByRole('status').filter({ hasText: '已在服务端创建' })).toBeVisible()
  await expect(page.getByRole('button', { name: '保存任务' })).toHaveCount(0)
  await expect(createProbeButton).toBeFocused()
  const revealedCreateProbeBox = await createProbeButton.evaluate((el) => {
    const rect = el.getBoundingClientRect()
    return {
      top: rect.top,
      bottom: rect.bottom,
      viewportHeight: window.innerHeight,
    }
  })
  expect(revealedCreateProbeBox.top).toBeGreaterThanOrEqual(0)
  expect(revealedCreateProbeBox.bottom).toBeLessThanOrEqual(revealedCreateProbeBox.viewportHeight)

  // 3. Alerts POST 502 -> read-only GET resync confirms new creation: restores focus on same tab, does NOT steal focus after switching tabs.
  await page.goto('/admin?section=alerts')
  const rulesTab = page.getByRole('tab', { name: /告警规则/ })
  const channelsTab = page.getByRole('tab', { name: /通知渠道/ })
  const createRuleButton = page.getByRole('button', { name: '新增规则' })
  await createRuleButton.click()
  await page.getByLabel('规则名称', { exact: true }).fill('Resync Created Rule')
  await page.getByLabel('Edge SG 01', { exact: true }).check()
  ruleSave502 = true
  await page.getByRole('button', { name: '保存规则' }).click()
  await expect(page.getByRole('alert').filter({ hasText: 'Synthetic rule create 502' })).toBeVisible()
  await page.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect(page.getByRole('status').filter({ hasText: '已在服务端创建' })).toBeVisible()
  await expect(page.getByRole('button', { name: '保存规则' })).toHaveCount(0)
  await expect(createRuleButton).toBeFocused()

  await channelsTab.click()
  await page.getByRole('button', { name: '新增渠道' }).click()
  await page.getByLabel('渠道名称', { exact: true }).fill('Resync Slow Channel')
  await page.getByLabel('Webhook URL', { exact: true }).fill('https://example.invalid/slow-hook')
  channelSave502 = true
  await page.getByRole('button', { name: '保存渠道' }).click()
  await expect(page.getByRole('alert').filter({ hasText: 'Synthetic channel create 502' })).toBeVisible()
  holdNextStateGet = true
  await page.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect.poll(() => releaseHeldStateGet !== null).toBe(true)
  await rulesTab.click()
  await expect(rulesTab).toBeFocused()
  releaseHeldStateGet?.()
  releaseHeldStateGet = null
  await expect(channelsTab).toContainText('1')
  await expect(page.locator('#alerts-panel-channels button[type="submit"]')).toHaveCount(0)
  await expect(rulesTab).toBeFocused()
  await channelsTab.click()
  await expect(page.getByRole('button', { name: '保存渠道' })).toHaveCount(0)
  await expect(page.locator('vite-error-overlay')).toHaveCount(0)
})
