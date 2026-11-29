import { Buffer } from 'node:buffer'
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

test('admin V2 status-first sections, security gates, and zero horizontal overflow hold at 1000px and 375px', async ({ page }) => {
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
      traffic_source: 'local',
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
      traffic_source: 'provider',
      traffic_limit_bytes: 250 * 1024 ** 3,
      traffic_reset_day: 15,
      traffic_next_reset_unix_ms: Date.UTC(2026, 11, 15, 0, 0, 0),
    },
  ]
  const probes = [
    {
      id: '20000001-0000-0000-0000-000000000001',
      name: 'Site HTTPS',
      weight: 10,
      kind: 'tcp',
      target: 'example.com:443',
      interval_seconds: 60,
      timeout_seconds: 5,
      enabled: true,
      node_ids: ['10000001-0000-0000-0000-000000000001'],
    },
  ]
  const rules = [
    {
      id: '30000001-0000-0000-0000-000000000001',
      name: 'High CPU',
      metric: 'cpu',
      threshold: 90,
      duration_seconds: 120,
      cooldown_seconds: 900,
      node_ids: ['10000001-0000-0000-0000-000000000001'],
      channel_ids: [],
      enabled: true,
    },
  ]
  let nodeSavePosts = 0
  let failNextNodeStateRefresh = false
  let failNextNodeSave502 = false
  let totpSetupCalls = 0

  await page.route('**/api/admin/state', async (route) => {
    if (failNextNodeStateRefresh) {
      failNextNodeStateRefresh = false
      await route.fulfill({
        status: 503,
        json: { error: 'Synthetic node save refresh failure' },
      })
      return
    }
    await route.fulfill({
      json: {
        ...initialState,
        nodes,
        probes,
        alert_rules: rules,
        channels: [],
        incidents: [],
        notification_failures: [],
      },
    })
  })
  await page.route('**/api/admin/nodes/*', async (route) => {
    nodeSavePosts++
    const body = route.request().postDataJSON()
    const idx = nodes.findIndex(item => item.id === body.id)
    if (idx >= 0) {
      nodes[idx] = {
        ...nodes[idx],
        ...body,
      }
    }
    if (failNextNodeSave502) {
      failNextNodeSave502 = false
      await route.fulfill({
        status: 502,
        json: { error: 'Synthetic node save 502' },
      })
      return
    }
    await route.fulfill({
      json: { ok: true },
    })
  })
  await page.route('**/api/admin/traffic-sources', route => route.fulfill({
    json: {
      sources: [],
      credential_key_ready: false,
    },
  }))
  await page.route('**/api/admin/theme/list', route => route.fulfill({
    json: {
      data: {
        active: 'emerald',
        themes: [
          {
            name: 'Emerald',
            short: 'emerald',
            version: '0.5.1',
          },
          {
            name: 'Example Komari',
            short: 'example-komari',
            version: '1.0.0',
          },
        ],
      },
    },
  }))
  await page.route('**/api/v1/nodes/*/probes*', route => route.fulfill({
    json: EMPTY_PROBE_HISTORY,
  }))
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

    // 1. Nodes at exact 1000px (2-pane list + summary) and 375px (list -> step-2 edit): local quota labels, post-save refresh recovery, and zero overflow.
    await page.goto('/admin?section=nodes')
    await expect(page.getByRole('navigation', { name: '管理页面' }).getByRole('link', { name: '节点', exact: true })).toHaveAttribute('aria-current', 'page')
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

      await expect(page.getByText('凭据未撤销', { exact: true })).toBeVisible()
      await expect(page.getByText('本地周期额度', { exact: true })).toBeVisible()
      await expect(page.getByRole('button', { name: '编辑节点' })).toBeVisible()
      await expect(page.getByRole('button', { name: '保存节点' })).toHaveCount(0)
      await expect(page.getByRole('button', { name: /高级配置/ })).toHaveCount(0)

      // Provider-metered node keeps local quota & reset clearly scoped to local stats in summary.
      await nodeList.getByRole('button', { name: /Core US 01/ }).click()
      await expect(page.getByRole('heading', { name: 'Core US 01', exact: true })).toBeVisible()
      await expect(page.getByText('服务商记录流量', { exact: true })).toBeVisible()
      await expect(page.getByText('本地周期额度', { exact: true })).toBeVisible()
      await expect(page.getByText('仅用于本地统计，不代表服务商额度或计费周期')).toBeVisible()
      await expect(page.getByText('本地下次重置：2026-12-15 00:00:00 UTC')).toBeVisible()
      await expectZeroOverflow()

      // Return-to-summary draft guard & focus path on Edge SG 01.
      await nodeList.getByRole('button', { name: /Edge SG 01/ }).click()
      await page.getByRole('button', { name: '编辑节点' }).click()
      await expect(page.getByRole('button', { name: /高级配置/ })).toHaveCount(0)
      await expectZeroOverflow()
      await page.getByLabel('公开备注').fill('Dirty summary return check')
      const returnSummaryButton = page.getByRole('button', { name: '返回摘要' })
      await returnSummaryButton.click()
      const discardDialog = page.getByRole('dialog', { name: '放弃未保存修改？' })
      await expect(discardDialog).toBeVisible()
      await discardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
      await expect(returnSummaryButton).toBeFocused()
      await returnSummaryButton.click()
      await discardDialog.getByRole('button', { name: '放弃修改并切换' }).click()
      await expect(edgeHeading).toBeFocused()
      await expect(page.getByRole('button', { name: '编辑节点' })).toBeVisible()
      await expect(page.getByRole('button', { name: '保存节点' })).toHaveCount(0)

      // POST 200 + GET 503 preserves committed state & reachable resync across return-to-summary and re-edit without replaying POST.
      await page.getByRole('button', { name: '编辑节点' }).click()
      await page.getByLabel('公开备注').fill('Committed remark awaiting refresh')
      failNextNodeStateRefresh = true
      await page.getByRole('button', { name: '保存节点' }).click()
      await expect(page.getByRole('alert').filter({ hasText: 'Synthetic node save refresh failure' })).toBeVisible()
      expect(nodeSavePosts).toBe(1)
      await page.getByRole('button', { name: '返回摘要' }).click()
      await expect(page.getByRole('button', { name: '编辑节点' })).toBeVisible()
      await expect(page.getByText('Committed remark awaiting refresh')).toBeVisible()
      await expect(page.getByRole('alert').filter({ hasText: 'Synthetic node save refresh failure' })).toBeVisible()
      await expect(page.getByRole('button', { name: '重新同步', exact: true })).toBeVisible()
      await page.getByRole('button', { name: '编辑节点' }).click()
      await expect(page.getByLabel('公开备注')).toHaveValue('Committed remark awaiting refresh')
      await expect(page.getByRole('button', { name: '重新同步', exact: true })).toBeVisible()
      await page.getByRole('button', { name: '返回摘要' }).click()
      await page.getByRole('button', { name: '重新同步', exact: true }).click()
      await expect(page.getByRole('status').filter({ hasText: '已重新同步最新状态' })).toBeVisible()
      await expect(page.getByText('Committed remark awaiting refresh')).toBeVisible()
      expect(nodeSavePosts).toBe(1)

      // Pending uncertain save (POST 502) remains visible and resyncable from summary after discarding back to summary.
      await page.getByRole('button', { name: '编辑节点' }).click()
      await page.getByLabel('公开备注').fill('Uncertain 502 remark')
      failNextNodeSave502 = true
      await page.getByRole('button', { name: '保存节点' }).click()
      await expect(page.getByRole('alert').filter({ hasText: 'Synthetic node save 502' })).toBeVisible()
      expect(nodeSavePosts).toBe(2)
      await page.getByRole('button', { name: '返回摘要' }).click()
      await discardDialog.getByRole('button', { name: '放弃修改并切换' }).click()
      await expect(page.getByRole('button', { name: '编辑节点' })).toBeVisible()
      await expect(page.getByRole('alert').filter({ hasText: 'Synthetic node save 502' })).toBeVisible()
      await page.getByRole('button', { name: '重新同步', exact: true }).click()
      await expect(page.getByRole('status').filter({ hasText: '已在服务端生效' })).toBeVisible()
      await expect(page.getByText('Uncertain 502 remark')).toBeVisible()
      expect(nodeSavePosts).toBe(2)
    }
    else {
      await expect(page.getByRole('button', { name: '编辑节点' })).toHaveCount(0)
      await expect(page.getByRole('button', { name: '保存节点' })).toHaveCount(0)
      await page.getByRole('button', { name: /Edge SG 01/ }).click()
      await expect(page.getByRole('button', { name: '返回节点列表' })).toBeVisible()
      await expect(page.getByRole('button', { name: /高级配置/ })).toHaveAttribute('aria-expanded', 'false')
      await expectZeroOverflow()
    }

    // 2. External traffic: status-first, fail-closed alert, folded read-only config, refresh stays enabled.
    await page.goto('/admin?section=traffic')
    await expectZeroOverflow()
    await expect(page.getByRole('alert')).toContainText('SENLUN_TRAFFIC_KEY_FILE')
    await expect(page.getByRole('button', { name: '刷新同步状态' })).toBeEnabled()
    const lockedToggle = page.getByRole('button', { name: /查看流量源配置（只读）/ })
    await expect(lockedToggle).toHaveAttribute('aria-expanded', 'false')
    await expect(page.getByLabel('来源名称（必填）')).toBeHidden()
    await lockedToggle.click()
    await expect(page.getByLabel('来源名称（必填）')).toBeVisible()
    await expect(page.getByLabel('来源名称（必填）')).toBeDisabled()
    await expect(page.getByRole('button', { name: '保存外部流量源' })).toBeDisabled()
    await expectZeroOverflow()

    // 3. Probes: status-first list, on-demand history panel, display-order guidance, and keyboard focus restoration on close.
    await page.goto('/admin?section=probes')
    await expectZeroOverflow()
    const probeList = page.getByRole('list', { name: '探测任务列表' })
    await expect(probeList).toContainText('Site HTTPS')
    await expect(page.getByRole('region', { name: '探测历史结果' })).toHaveCount(0)
    await expect(page.getByRole('button', { name: '保存任务' })).toHaveCount(0)
    await page.getByRole('button', { name: '查看历史结果' }).click()
    await expect(page.getByRole('region', { name: '探测历史结果' })).toBeVisible()
    await page.getByRole('button', { name: '收起历史结果' }).click()
    await expect(page.getByRole('region', { name: '探测历史结果' })).toHaveCount(0)

    const createProbeButton = page.getByRole('button', { name: '新增任务' })
    await createProbeButton.click()
    await expect(page.getByRole('heading', { name: '新增探测任务', exact: true })).toBeFocused()
    await expect(page.getByText('数值越小越靠前，同值按创建顺序；探测频率由间隔控制。')).toBeVisible()
    await expectZeroOverflow()
    await page.getByRole('button', { name: '返回探测任务' }).click()
    await expect(createProbeButton).toBeFocused()

    const editProbeButton = probeList.getByRole('listitem').filter({ hasText: 'Site HTTPS' }).getByRole('button', { name: '编辑' })
    await editProbeButton.click()
    await page.getByLabel('名称', { exact: true }).fill('Site HTTPS Dirty Close')
    const cancelProbeButton = page.getByRole('button', { name: '取消编辑' })
    await cancelProbeButton.click()
    const probeDiscardDialog = page.getByRole('dialog', { name: '放弃未保存修改？' })
    await probeDiscardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
    await expect(cancelProbeButton).toBeFocused()
    await cancelProbeButton.click()
    await probeDiscardDialog.getByRole('button', { name: '放弃修改并切换' }).click()
    await expect(editProbeButton).toBeFocused()

    // 4. Alerts: top tabs, global-scope save lock, focus restoration on close, and isolated rule & channel drafts across tabs.
    await page.goto('/admin?section=alerts')
    await expectZeroOverflow()
    const rulesTab = page.getByRole('tab', { name: /告警规则/ })
    const channelsTab = page.getByRole('tab', { name: /通知渠道/ })
    const incidentsTab = page.getByRole('tab', { name: /告警事件/ })
    await expect(rulesTab).toHaveAttribute('aria-selected', 'true')
    await expect(rulesTab).toContainText('1')
    await expect(channelsTab).toContainText('0')
    await expect(incidentsTab).toContainText('0')

    const createRuleButton = page.getByRole('button', { name: '新增规则' })
    await createRuleButton.click()
    await page.getByRole('button', { name: '返回告警规则' }).click()
    await expect(createRuleButton).toBeFocused()

    const editRuleButton = page.getByRole('list', { name: '告警规则列表' }).getByRole('listitem').filter({ hasText: 'High CPU' }).getByRole('button', { name: '编辑' })
    await editRuleButton.click()
    await page.getByRole('radio', { name: '所有活动节点（含之后注册）', exact: true }).check()
    const saveRuleButton = page.getByRole('button', { name: '保存规则' })
    await expect(page.getByText('请先勾选上方范围扩大确认')).toBeVisible()
    await expect(saveRuleButton).toBeDisabled()
    await page.getByLabel('确认改为应用于所有活动节点').check()
    await expect(saveRuleButton).toBeEnabled()
    await page.getByLabel('确认改为应用于所有活动节点').uncheck()
    await expect(saveRuleButton).toBeDisabled()

    const cancelRuleButton = page.getByRole('button', { name: '取消编辑' })
    await cancelRuleButton.click()
    const alertsDiscardDialog = page.getByRole('dialog', { name: '放弃未保存修改？' })
    await alertsDiscardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
    await expect(cancelRuleButton).toBeFocused()
    await cancelRuleButton.click()
    await alertsDiscardDialog.getByRole('button', { name: '放弃修改并切换' }).click()
    await expect(editRuleButton).toBeFocused()

    await channelsTab.click()
    const createChannelButton = page.getByRole('button', { name: '新增渠道' })
    await createChannelButton.click()
    await page.getByLabel('渠道名称', { exact: true }).fill('Channel Dirty Focus Check')
    const cancelChannelButton = page.getByRole('button', { name: '取消编辑' })
    await cancelChannelButton.click()
    await alertsDiscardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
    await expect(cancelChannelButton).toBeFocused()
    await cancelChannelButton.click()
    await alertsDiscardDialog.getByRole('button', { name: '放弃修改并切换' }).click()
    await expect(createChannelButton).toBeFocused()

    await rulesTab.click()
    await createRuleButton.click()
    await page.getByLabel('规则名称', { exact: true }).fill('Draft Rule Across Tabs')
    await channelsTab.click()
    await expect(page.getByRole('dialog', { name: '放弃未保存修改？' })).toHaveCount(0)
    await createChannelButton.click()
    await page.getByLabel('渠道名称', { exact: true }).fill('Draft Channel Across Tabs')
    await incidentsTab.click()
    await expect(page.getByText('尚无告警事件。')).toBeVisible()
    await rulesTab.click()
    await expect(page.getByLabel('规则名称', { exact: true })).toHaveValue('Draft Rule Across Tabs')
    await channelsTab.click()
    await expect(page.getByLabel('渠道名称', { exact: true })).toHaveValue('Draft Channel Across Tabs')
    await expectZeroOverflow()

    // Discard dirty alerts drafts cleanly before leaving to Themes.
    await page.getByRole('navigation', { name: '管理页面' }).getByRole('link', { name: '主题', exact: true }).click()
    const leaveAlertsDialog = page.getByRole('dialog', { name: '放弃未保存修改？' })
    await expect(leaveAlertsDialog).toContainText('通知渠道与告警规则')
    await leaveAlertsDialog.getByRole('button', { name: '放弃修改并离开' }).click()

    // 5. Themes: unified status list first, install folded behind dual ZIP + trust gate.
    await expect(page).toHaveURL('/admin?section=themes')
    await expectZeroOverflow()
    const themeList = page.getByRole('list', { name: '已安装主题列表' })
    await expect(themeList).toContainText('Emerald')
    await expect(themeList).toContainText('当前使用')
    await expect(themeList).toContainText('Example Komari')
    await expect(themeList.getByRole('button', { name: '启用主题' })).toBeVisible()
    const installToggle = page.getByRole('button', { name: /安装主题包/ })
    await expect(installToggle).toHaveAttribute('aria-expanded', 'false')
    await installToggle.click()
    await expect(page.getByText('同源脚本风险提示')).toBeVisible()
    await expect(page.getByText(/ZIP 上限 16 MiB/)).toBeVisible()
    const installButton = page.getByRole('button', { name: '安装主题', exact: true })
    await expect(installButton).toBeDisabled()
    await page.locator('#theme-zip-input').setInputFiles({
      name: 'synthetic-theme.zip',
      mimeType: 'application/zip',
      buffer: Buffer.from(`504b0506${'00'.repeat(18)}`, 'hex'),
    })
    await expect(installButton).toBeDisabled()
    await page.getByLabel('我信任该主题的发布者及其 JavaScript 代码').check()
    await expect(installButton).toBeEnabled()
    await expectZeroOverflow()

    // 6. Site settings: interval range hints and zero overflow.
    await page.goto('/admin?section=site')
    await expect(page.getByText('范围 1–300 秒')).toBeVisible()
    await expect(page.getByText('范围 5–300 秒')).toBeVisible()
    await expectZeroOverflow()

    // 7. Account security: overview separates password and TOTP into isolated flows and restores keyboard focus on close.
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
