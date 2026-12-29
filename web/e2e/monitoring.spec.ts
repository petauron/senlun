import type { NodeStatus, SelectedTraffic, WireClient } from '../src/utils/rpc'
import { Buffer } from 'node:buffer'
import { readFile } from 'node:fs/promises'
import AxeBuilder from '@axe-core/playwright'
import { expect, test } from '@playwright/test'
import { login } from './auth'
import { createSyntheticNodeRpc } from './synthetic-node-rpc'

test('real Agent is visible through the card, list, search, detail, and history flow', async ({ page }) => {
  const consoleErrors: string[] = []
  page.on('console', (message) => {
    if (message.type() === 'error')
      consoleErrors.push(message.text())
  })

  await login(page)
  await expect(page.getByRole('banner')).toBeVisible()
  await expect(page.getByRole('link', { name: /返回 .* 首页/ })).toHaveAttribute('href', '/')
  await expect(page.getByRole('button', { name: '访问者信息' })).toBeVisible()
  const cardLink = page.getByRole('link', { name: '查看 e2e-node 节点详情' })
  await expect(cardLink).toBeVisible({ timeout: 20_000 })
  const card = page.getByTestId('node-card').filter({ has: cardLink })
  await expect(card).toContainText('e2e-node')
  await expect(card.getByLabel(/^最近 .+的平均延迟与探测结果，每格约 \d+ 分钟$/)).toBeVisible()
  const flag = card.getByRole('img', { name: 'SG', exact: true })
  await expect(flag).toHaveAttribute('src', '/assets/flags/sg.svg')
  await expect.poll(() => flag.evaluate(image => (image as HTMLImageElement).naturalWidth)).toBeGreaterThan(0)

  // Color contrast tuning is tracked separately from structural accessibility semantics.
  const cardAccessibility = await new AxeBuilder({ page }).disableRules(['color-contrast']).analyze()
  expect(cardAccessibility.violations.filter(({ impact }) => impact === 'serious' || impact === 'critical')).toEqual([])

  await card.getByRole('button', { name: /^e2e-node .+ 延迟$/ }).first().click()
  await expect(page.getByRole('dialog', { name: /e2e-node 延迟/ })).toBeVisible()
  await expect(page).toHaveURL('/')
  await page.keyboard.press('Escape')
  await expect(page.getByRole('dialog', { name: /e2e-node 延迟/ })).toBeHidden()

  const compact = await page.evaluate(() => innerWidth <= 640)
  if (compact)
    await page.getByRole('button', { name: /资源与费用/ }).click()
  const valueTrigger = page.getByRole('button', { name: '查看剩余价值详情' })
  await valueTrigger.focus()
  await valueTrigger.press('Enter')
  await expect(valueTrigger).toHaveAttribute('aria-expanded', 'true')
  const valuePanel = page.getByRole('region', { name: '剩余价值详情' })
  await expect(valuePanel).toBeVisible()
  await expect(valuePanel.getByText('总价值', { exact: true })).toBeVisible()
  await expect(page.getByRole('button', { name: '关闭价值详情' })).toBeFocused()
  await expect(page.getByText('月均支出', { exact: true })).toBeVisible()
  await page.getByRole('combobox', { name: '切换金额显示币种' }).click()
  await page.getByRole('option', { name: 'USD', exact: true }).click()
  await expect(valueTrigger).toContainText('USD')
  expect(await page.evaluate(() => localStorage.getItem('fin_currency'))).toBe('USD')
  await expect(valuePanel).toContainText('月均按 30 天折算')
  await page.keyboard.press('Escape')
  await expect(valueTrigger).toHaveAttribute('aria-expanded', 'false')
  await expect(valueTrigger).toBeFocused()
  await page.reload()
  if (compact)
    await page.getByRole('button', { name: /资源与费用/ }).click()
  await expect(valueTrigger).toContainText('USD')

  await page.getByRole('button', { name: '列表视图' }).click()
  await expect(page.getByRole('table', { name: '节点列表' })).toBeVisible()
  const rowLink = page.getByRole('link', { name: /查看 e2e-node 节点详情，当前在线/ })
  await expect(rowLink).toBeVisible()

  const listAccessibility = await new AxeBuilder({ page }).disableRules(['color-contrast']).analyze()
  expect(listAccessibility.violations.filter(({ impact }) => impact === 'serious' || impact === 'critical')).toEqual([])

  await page.getByRole('button', { name: /e2e-node 延迟 \/ .+详情/ }).click()
  await expect(page.getByRole('dialog', { name: /e2e-node 延迟/ })).toBeVisible()
  await expect(page).toHaveURL('/')
  await page.keyboard.press('Escape')
  await expect(page.getByRole('dialog', { name: /e2e-node 延迟/ })).toBeHidden()

  const cpuSort = page.getByRole('button', { name: /^CPU/ })
  await cpuSort.click()
  await expect(page.getByRole('columnheader', { name: /CPU/ })).toHaveAttribute('aria-sort', 'ascending')
  await cpuSort.click()
  await expect(page.getByRole('columnheader', { name: /CPU/ })).toHaveAttribute('aria-sort', 'descending')

  const search = page.getByRole('textbox', { name: '搜索节点' })
  await search.fill('missing-node')
  await expect(page.getByText('暂无节点')).toBeVisible()
  await search.fill('e2e-node')
  await expect(rowLink).toBeVisible()

  await rowLink.focus()
  await rowLink.press('Enter')
  await expect(page).toHaveURL(/\/instance\/[0-9a-f-]+$/)
  await expect(page.getByRole('button', { name: '访问者信息' })).toBeVisible()
  await expect(page.getByText('节点价格', { exact: true }).locator('../..')).toContainText(/\$[\d,.]+\s*USD/)
  await expect(page.getByText('剩余价值', { exact: true }).locator('../..')).toContainText(/\$[\d,.]+\s*USD/)
  await expect(page.getByText('e2e-node', { exact: true })).toBeVisible()
  await expect(page.getByText('在线', { exact: true })).toBeVisible()
  await expect(page.getByText('CPU', { exact: true }).first()).toBeVisible()
  await expect(page.getByRole('tab', { name: '6h', exact: true })).toBeVisible()

  const accessibility = await new AxeBuilder({ page }).analyze()
  const seriousViolations = accessibility.violations.filter(({ impact }) =>
    impact === 'serious' || impact === 'critical',
  )
  expect(seriousViolations).toEqual([])
  expect(consoleErrors).toEqual([])

  await page.getByRole('button', { name: '返回节点列表' }).click()
  await expect(page).toHaveURL('/')
  await page.getByRole('button', { name: '卡片视图' }).click()
  const returnedCardLink = page.getByRole('link', { name: '查看 e2e-node 节点详情' })
  await expect(returnedCardLink).toBeVisible()
  await returnedCardLink.focus()
  await returnedCardLink.press('Enter')
  await expect(page).toHaveURL(/\/instance\/[0-9a-f-]+$/)
})

test('the first failed connection recovers without reloading the page', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name === 'mobile-chromium', 'Desktop-only non-responsive test')
  await login(page, '/admin')
  await expect(page.getByRole('button', { name: '访问者信息' })).toHaveCount(0)
  let failRequests = true
  await page.route('**/api/public', async (route) => {
    if (failRequests)
      await route.fulfill({ status: 503, body: 'Service temporarily unavailable' })
    else
      await route.continue()
  })
  await page.goto('/')
  await expect(page.getByText('连接服务器失败，正在自动重试。请检查网络设置。')).toBeVisible()
  failRequests = false
  await expect(page.getByRole('link', { name: '查看 e2e-node 节点详情' })).toBeVisible({ timeout: 20_000 })
  await expect(page.getByText('连接服务器失败，正在自动重试。请检查网络设置。')).toBeHidden()
})

test('home rates, capacity, and local traffic usage follow the same fast poll', async ({ page }) => {
  const source = '00000000-0000-4000-8000-000000000401'
  const neighbor = '00000000-0000-4000-8000-000000000402'
  const otherGroupNode = '00000000-0000-4000-8000-000000000403'
  const japanIds = [
    '00000000-0000-4000-8000-000000000404',
    '00000000-0000-4000-8000-000000000405',
  ]
  let frame = 0
  const serveNodes = createSyntheticNodeRpc([
    {
      uuid: source,
      name: 'frame-source',
      region: 'SG',
      group: 'Frame',
    },
    {
      uuid: neighbor,
      name: 'frame-neighbor',
      region: 'SG',
      group: 'Frame',
    },
    {
      uuid: otherGroupNode,
      name: 'frame-other-group',
      region: 'JP',
      group: 'Other',
    },
    ...japanIds.map((uuid, index) => ({
      uuid,
      name: `frame-jp-${index + 1}`,
      region: 'JP',
      group: 'Frame',
    })),
  ], undefined, (uuid, status, latest) => {
    const version = latest ? frame : 0
    if (uuid === otherGroupNode)
      return { ...status, online: version === 0 }
    if (japanIds.includes(uuid)) {
      return {
        ...status,
        online: version === 1,
        net_out: 2,
        net_in: 3,
      }
    }
    if (uuid === neighbor) {
      return {
        ...status,
        online: version !== 1,
        net_out: 30,
        net_in: 40,
      }
    }
    const used = version ? 12 : 8
    return {
      ...status,
      online: true,
      net_out: 10 + version * 40,
      net_in: 20 + version * 40,
      ram: version ? 96 : 32,
      ram_total: version ? 256 : 128,
      swap: 0,
      swap_total: version ? 0 : 16,
      disk: version ? 16 : 64,
      disk_total: version ? 128 : 256,
      selected_traffic: {
        source: 'local',
        status: version === 2
          ? 'no_data'
          : 'ready',
        used_bytes: version === 2
          ? null
          : used,
        limit_bytes: 32,
        up_bytes: version === 2
          ? null
          : 4,
        down_bytes: version === 2
          ? null
          : used - 4,
        percentage: version === 2
          ? null
          : used / 32 * 100,
      },
    }
  })
  await page.clock.install()
  await page.addInitScript(() => {
    localStorage.setItem('nodeSelectedGroup', 'Frame')
    localStorage.setItem('nodeViewMode', 'card')
  })
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.earthViewMode = 'maps'
    payload.data.dataUpdateInterval = 3
    await route.fulfill({ response, json: payload })
  })
  await page.route('**/api/rpc2', route => serveNodes(route, route.request().postDataJSON()))
  await login(page)
  if (await page.evaluate(() => innerWidth <= 640))
    await page.getByRole('button', { name: /地区流量/ }).click()

  await expect(page.getByRole('link', { name: '查看 frame-source 节点详情' })).toBeVisible()
  const region = page.getByTestId('earth-map').locator('button[data-code="SG"]')
  await region.click()
  await region.focus()
  await expect(page.getByRole('link', { name: '查看 frame-other-group 节点详情' })).toHaveCount(0)

  // Capture the other readouts on the first animation frame with the new headline.
  async function readFrame(total: string) {
    const handle = await page.waitForFunction((expected) => {
      const headline = document.querySelector('.headline > div:last-child strong')?.textContent?.replace(/\s/g, '')
      if (headline !== expected)
        return null
      const buttons = document.querySelectorAll<HTMLButtonElement>('[aria-label="地区上下行速率"] button[data-code]')
      const button = Array.from(buttons).find(item => item.dataset.code === 'SG')
      const rows = document.querySelectorAll<HTMLTableRowElement>('[aria-label="地区节点速率"] tbody tr')
      const card = document.querySelector('[data-testid="node-card"] a[aria-label="查看 frame-source 节点详情"]')
        ?.closest('[data-testid="node-card"]')
      const value = (element?: Element | null) => element?.textContent?.trim().replace(/\s+/g, ' ') ?? null
      return {
        headline,
        order: Array.from(buttons, item => item.dataset.code),
        up: value(button?.querySelector('.up')),
        down: value(button?.querySelector('.down')),
        expanded: button?.getAttribute('aria-expanded'),
        focused: document.activeElement === button,
        rows: Array.from(rows, row => Array.from(row.cells, cell => cell.textContent?.trim())),
        memory: value(card?.querySelector('[data-testid="memory-usage"]')),
        disk: value(card?.querySelector('[data-testid="disk-usage"]')),
        usage: value(card?.querySelector('[role="group"][aria-label^="本地流量，"]')),
        status: value(card?.querySelector('[role="status"][title]')),
      }
    }, total, { polling: 'raf' })
    try {
      return await handle.jsonValue()
    }
    finally {
      await handle.dispose()
    }
  }

  const expanded = { expanded: 'true', focused: true }
  expect(await readFrame('↑40↓60B/s')).toEqual({
    ...expanded,
    headline: '↑40↓60B/s',
    order: ['SG', 'JP'],
    up: '40 B/s',
    down: '60 B/s',
    rows: [
      ['frame-neighbor', '30 B/s', '40 B/s'],
      ['frame-source', '10 B/s', '20 B/s'],
    ],
    memory: '32 B / 128 B',
    disk: '64 B / 256 B',
    usage: '8 B / 32B',
    status: null,
  })
  const fastFrames = [
    {
      headline: '↑54↓66B/s',
      order: ['JP', 'SG'],
      up: '50 B/s',
      down: '60 B/s',
      rows: [
        ['frame-source', '50 B/s', '60 B/s'],
        ['frame-neighbor', '离线', '—'],
      ],
      usage: '12 B / 32B',
      status: null,
    },
    {
      headline: '↑120↓140B/s',
      order: ['SG', 'JP'],
      up: '120 B/s',
      down: '140 B/s',
      rows: [
        ['frame-source', '90 B/s', '100 B/s'],
        ['frame-neighbor', '30 B/s', '40 B/s'],
      ],
      usage: '暂无用量 / 32B',
      status: '尚无本周期本地采样',
    },
  ]
  for (const expected of fastFrames) {
    frame++
    const [visible] = await Promise.all([
      readFrame(expected.headline),
      page.clock.fastForward(3000),
    ])
    expect(visible).toEqual({
      ...expected,
      ...expanded,
      memory: '96 B / 256 B',
      disk: '16 B / 128 B',
    })
  }
})

test('minute history displays counted failures and exact statistics on desktop and mobile', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name === 'mobile-chromium', 'Desktop-only non-responsive test')
  const errors: string[] = []
  page.on('pageerror', error => errors.push(error.message))
  await page.route('**/api/v1/nodes/*/probes?*', async (route) => {
    const now = Date.now()
    await route.fulfill({
      json: {
        tasks: [
          {
            id: 'minute-probe',
            name: 'minute-probe',
            kind: 'tcp',
            interval_seconds: 5,
          },
        ],
        records: [
          {
            task_id: 'minute-probe',
            collected_at_unix_ms: now,
            received_at_unix_ms: now,
            latency_ms: 12.5,
            success: false,
            error: 'timeout',
            aggregated: true,
            samples: 10,
            failed_samples: 2,
            resolution_ms: 60000,
          },
        ],
        chart: [
          {
            task_id: 'minute-probe',
            received_at_unix_ms: now,
            latency_ms: 12.5,
            samples: 10,
            failed_samples: 2,
          },
        ],
        summary: [
          {
            task_id: 'minute-probe',
            samples: 10,
            loss_percent: 20,
            avg_latency_ms: 12.5,
            min_latency_ms: 5,
            max_latency_ms: 30,
            latest_latency_ms: 15,
            p50_latency_ms: 12,
            p95_latency_ms: 28,
            p99_latency_ms: 29,
            p99_p50_ratio: 1.4167,
          },
        ],
        chart_source_points: 10,
        history_resolution_ms: 60000,
        chart_bucket_ms: 60000,
        range_start_unix_ms: now - 3_600_000,
        range_end_unix_ms: now,
      },
    })
  })
  await login(page)
  await page.getByRole('link', { name: '查看 e2e-node 节点详情' }).click()
  await page.getByText('图表选项与导出', { exact: true }).click()
  await expect(page.getByText('较早历史按分钟汇总，峰值、失败次数和延迟分位数保留。')).toBeVisible()
  const analysis = page.getByRole('region', { name: '延迟数据分析' })
  await analysis.getByText('详细统计', { exact: true }).click()
  await expect(analysis).toContainText('28 ms')
  expect(errors).toEqual([])
})

test('probe history does not leave stale metrics visible after refresh fails', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name === 'mobile-chromium', 'Desktop-only non-responsive test')
  let responseMode: 'data' | 'error' | 'empty' = 'data'
  let releaseEmptyResponse: (() => void) | undefined
  await page.route('**/api/v1/nodes/*/probes?*', async (route) => {
    if (responseMode === 'error') {
      await route.fulfill({
        status: 503,
        json: { error: '探测暂不可用' },
      })
      return
    }
    if (responseMode === 'empty')
      await new Promise<void>((resolve) => { releaseEmptyResponse = resolve })
    await route.fulfill({
      json: {
        tasks: responseMode === 'empty'
          ? []
          : [
              {
                id: 'e2e-probe',
                name: 'e2e-probe',
                kind: 'icmp',
                interval_seconds: 60,
              },
            ],
        records: [],
        chart: [],
        summary: [],
        chart_source_points: 0,
        chart_bucket_ms: 3601,
        range_start_unix_ms: Date.now() - 3_600_000,
        range_end_unix_ms: Date.now(),
      },
    })
  })
  await login(page)
  await page.getByRole('link', { name: '查看 e2e-node 节点详情' }).click()
  await expect(page.getByRole('region', { name: '延迟数据分析' })).toBeVisible()

  responseMode = 'error'
  await page.getByRole('button', { name: '立即刷新' }).click()
  await expect(page.getByRole('alert')).toContainText('探测暂不可用')
  await expect(page.getByRole('region', { name: '延迟数据分析' })).toHaveCount(0)

  responseMode = 'empty'
  await page.getByRole('button', { name: '重新尝试' }).click()
  await expect.poll(() => releaseEmptyResponse !== undefined).toBe(true)
  await expect(page.getByRole('status').filter({ hasText: '正在读取探测记录…' })).toBeVisible()
  releaseEmptyResponse?.()
  await expect(page.getByText('暂无延迟数据')).toBeVisible()
  await expect(page.getByRole('alert')).toHaveCount(0)
})

test('probe line focus restores the prior selection and keeps analysis and exports usable', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name === 'mobile-chromium', 'Desktop-only non-responsive test')
  await page.route('**/api/v1/nodes/*/probes?*', async (route) => {
    await route.fulfill({
      json: {
        tasks: [
          {
            id: 'e2e-probe',
            name: 'e2e-probe',
            kind: 'tcp',
            interval_seconds: 60,
          },
          {
            id: 'e2e-probe-2',
            name: 'e2e-probe-2',
            kind: 'icmp',
            interval_seconds: 30,
          },
        ],
        records: [
          {
            task_id: 'e2e-probe',
            collected_at_unix_ms: Date.now(),
            received_at_unix_ms: Date.now(),
            latency_ms: 20,
            success: true,
            error: null,
          },
        ],
        chart: [
          {
            task_id: 'e2e-probe',
            received_at_unix_ms: Date.now(),
            latency_ms: 20,
            failed_samples: 0,
            samples: 1,
          },
          {
            task_id: 'e2e-probe-2',
            received_at_unix_ms: Date.now(),
            latency_ms: 40,
            failed_samples: 1,
            samples: 2,
          },
        ],
        summary: [
          {
            task_id: 'e2e-probe',
            samples: 4,
            loss_percent: 25,
            avg_latency_ms: 20,
            min_latency_ms: 10,
            max_latency_ms: 30,
            latest_latency_ms: 20,
            p50_latency_ms: 20,
            p95_latency_ms: 27,
            p99_latency_ms: 29,
            p99_p50_ratio: 0.45,
          },
          {
            task_id: 'e2e-probe-2',
            samples: 2,
            loss_percent: 50,
            avg_latency_ms: 40,
            min_latency_ms: 40,
            max_latency_ms: 40,
            latest_latency_ms: 40,
            p50_latency_ms: 40,
            p95_latency_ms: 40,
            p99_latency_ms: 40,
            p99_p50_ratio: 0,
          },
        ],
        chart_source_points: 3,
        chart_bucket_ms: 3601,
        range_start_unix_ms: Date.now() - 3_600_000,
        range_end_unix_ms: Date.now(),
      },
    })
  })
  await login(page)
  await page.getByRole('link', { name: '查看 e2e-node 节点详情' }).click()
  const analysis = page.getByRole('region', { name: '延迟数据分析' })
  await analysis.getByText('详细统计', { exact: true }).click()
  await expect(analysis.getByRole('button', { name: '仅看 e2e-probe', exact: true })).toHaveAttribute('aria-pressed', 'false')
  await expect(analysis).toContainText('27 ms')
  await expect(analysis).toContainText('P99')
  await expect(analysis).toContainText('0.45')
  await expect(analysis.getByText('丢包', { exact: true })).toHaveCount(2)
  const series = analysis.getByRole('button', { name: '隐藏 e2e-probe 曲线' })
  await expect(series).toHaveAttribute('aria-pressed', 'true')
  await analysis.getByRole('button', { name: '仅看 e2e-probe-2' }).click()
  await expect(analysis.getByRole('button', { name: '仅看 e2e-probe-2' })).toHaveAttribute('aria-pressed', 'true')
  await expect(analysis.getByRole('button', { name: '显示 e2e-probe 曲线' })).toHaveAttribute('aria-pressed', 'false')
  await analysis.getByRole('button', { name: '仅看 e2e-probe-2' }).click()
  await expect(series).toHaveAttribute('aria-pressed', 'true')
  await analysis.getByRole('combobox', { name: '分析任务' }).click()
  await page.getByRole('option', { name: 'e2e-probe', exact: true }).click()
  await expect(analysis.getByRole('button', { name: '仅看 e2e-probe', exact: true })).toHaveAttribute('aria-pressed', 'false')
  await page.getByText('图表选项与导出', { exact: true }).click()
  await page.getByRole('button', { name: '丢包率', exact: true }).click()
  const smoothing = page.getByRole('button', { name: '平滑峰值', exact: true })
  await smoothing.click()
  await expect(smoothing).toHaveAttribute('aria-pressed', 'true')
  for (const name of ['暂停刷新', '立即刷新', 'PNG', 'CSV'])
    await expect(page.getByRole('button', { name, exact: true }).locator('svg')).toHaveCount(1)
  const chart = page.locator('[aria-label="探测延迟和丢包率曲线，左右轴分别为毫秒和百分比，长时间缺报为断点"]')
  await expect(chart).toBeVisible()
  await chart.hover()
  await expect(chart.getByText('e2e-probe 延迟')).toBeVisible()
  await expect(chart.getByText('e2e-probe 丢包率')).toBeVisible()
  await expect(chart.getByText('e2e-probe-2 丢包率')).toBeVisible()
  await expect(chart.getByText('20 ms', { exact: true })).toBeVisible()
  await expect(chart.getByText('50.00%', { exact: true })).toBeVisible()
  const csvPromise = page.waitForEvent('download')
  await page.getByRole('button', { name: 'CSV', exact: true }).click()
  const csvDownload = await csvPromise
  expect(csvDownload.suggestedFilename()).toMatch(/^senlun-ping-[\w-]+-1h\.csv$/)
  const csv = await readFile(await csvDownload.path(), 'utf8')
  expect(csv).toContain('"e2e-probe 丢包率(%)"')
  expect(csv).toContain('"e2e-probe-2 丢包率(%)"')
  expect(csv).toContain('"50"')
  const pngPromise = page.waitForEvent('download')
  await page.getByRole('button', { name: 'PNG', exact: true }).click()
  const pngDownload = await pngPromise
  expect(pngDownload.suggestedFilename()).toMatch(/^senlun-ping-[\w-]+-1h\.png$/)
  expect((await readFile(await pngDownload.path())).subarray(0, 8)).toEqual(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]))
  const firstOverview = analysis.getByRole('group', { name: '线路 e2e-probe', exact: true })
  const secondOverview = analysis.getByRole('group', { name: '线路 e2e-probe-2', exact: true })
  await expect(firstOverview).toContainText(/丢包\s*25\.00%/)
  await expect(secondOverview).toContainText(/丢包\s*50\.00%/)
  const layout = page.getByRole('group', { name: '图表布局' })
  await expect(layout.getByRole('button', { name: '合图' })).toHaveAttribute('aria-pressed', 'true')
  await layout.getByRole('button', { name: '分图' }).click()
  await expect(layout.getByRole('button', { name: '分图' })).toHaveAttribute('aria-pressed', 'true')
  await expect(chart).toHaveCount(0)
  const latencyChart = page.locator('[aria-label="独立延迟曲线，纵轴为毫秒，长时间缺报为断点"]')
  const failureChart = page.locator('[aria-label="独立丢包率曲线，纵轴为百分比，长时间缺报为断点"]')
  await expect(latencyChart).toBeVisible()
  await expect(failureChart).toBeVisible()
  await failureChart.hover()
  await expect(failureChart.getByText('50.00%', { exact: true })).toBeVisible()
  const delay = page.getByRole('button', { name: '延迟', exact: true })
  await delay.click()
  await expect(latencyChart).toHaveCount(0)
  await expect(failureChart).toBeVisible()
  await delay.click()
  await expect(latencyChart).toBeVisible()
  await layout.getByRole('button', { name: '合图' }).click()
  await expect(chart).toBeVisible()
  await expect(failureChart).toHaveCount(0)
  await smoothing.click()
  await expect(smoothing).toHaveAttribute('aria-pressed', 'false')
  const failures = page.getByRole('button', { name: '丢包率', exact: true })
  await failures.click()
  await expect(failures).toHaveAttribute('aria-pressed', 'false')
  await failures.click()
  await expect(failures).toHaveAttribute('aria-pressed', 'true')
  await series.click()
  await expect(analysis.getByRole('button', { name: '显示 e2e-probe 曲线' })).toHaveAttribute('aria-pressed', 'false')
  await analysis.getByRole('button', { name: '仅看此任务' }).click()
  await expect(analysis.getByRole('button', { name: '隐藏 e2e-probe 曲线' })).toHaveAttribute('aria-pressed', 'true')
  await expect(analysis.getByRole('button', { name: '显示 e2e-probe-2 曲线' })).toHaveAttribute('aria-pressed', 'false')
})

test('probe auto-refresh pauses without blocking range changes or manual refresh', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name === 'mobile-chromium', 'Desktop-only non-responsive test')
  await page.clock.install()
  const requests: string[] = []
  await page.route('**/api/v1/nodes/*/probes?*', async (route) => {
    requests.push(route.request().url())
    await route.fulfill({
      json: {
        tasks: [
          {
            id: 'e2e-probe',
            name: 'e2e-probe',
            kind: 'tcp',
            interval_seconds: 60,
          },
        ],
        records: [],
        chart: [],
        summary: [],
        chart_source_points: 0,
        chart_bucket_ms: 3601,
        range_start_unix_ms: Date.now() - 3_600_000,
        range_end_unix_ms: Date.now(),
      },
    })
  })
  await login(page)
  await page.getByRole('link', { name: '查看 e2e-node 节点详情' }).click()
  const pause = page.getByRole('button', { name: '暂停刷新' })
  await expect(pause).toBeVisible()
  await expect.poll(() => requests.length).toBe(1)
  await page.clock.runFor(59_000)
  expect(requests).toHaveLength(1)
  await page.clock.runFor(2_000)
  await expect.poll(() => requests.length).toBe(2)
  await pause.click()
  const resume = page.getByRole('button', { name: '自动刷新' })
  await expect(resume).toBeVisible()
  await expect(resume.locator('svg')).toHaveCount(1)
  await page.clock.runFor(61_000)
  expect(requests).toHaveLength(2)

  await page.getByRole('tablist', { name: '历史图表时间范围' }).getByRole('tab', { name: '6h' }).click()
  await expect.poll(() => requests.length).toBe(3)
  expect(requests[2]).toContain('hours=6')
  await page.getByRole('button', { name: '立即刷新' }).click()
  await expect.poll(() => requests.length).toBe(4)
  await page.clock.runFor(61_000)
  expect(requests).toHaveLength(4)

  await resume.click()
  expect(requests).toHaveLength(4)
  await expect(page.getByRole('button', { name: '立即刷新' })).toBeEnabled()
  await page.clock.runFor(59_000)
  expect(requests).toHaveLength(4)
  await page.clock.runFor(2_000)
  await expect.poll(() => requests.length).toBe(5)
  await page.evaluate(() => Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' }))
  await page.clock.runFor(61_000)
  expect(requests).toHaveLength(5)
  await page.evaluate(() => Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' }))
  await page.clock.runFor(61_000)
  await expect.poll(() => requests.length).toBe(6)
})

test('returning from a direct detail waits for home members and preserves saved group and currency', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name === 'mobile-chromium', 'Desktop-only non-responsive test')
  const id = '00000000-0000-4000-8000-000000000398'
  const serveNodes = createSyntheticNodeRpc([
    {
      uuid: id,
      name: 'direct-detail',
      group: 'Detail',
      currency: 'CNY',
    },
    {
      uuid: '00000000-0000-4000-8000-000000000399',
      name: 'saved-group-node',
      group: 'Retained',
      currency: 'USD',
    },
  ])
  await page.addInitScript(() => {
    localStorage.setItem('nodeSelectedGroup', 'Retained')
    localStorage.setItem('fin_currency', 'EUR')
  })
  let releaseHome: (() => void) | undefined
  await page.route('**/api/rpc2', async (route) => {
    const body = route.request().postDataJSON()
    if (body.method === 'common:getDashboard' && !body.params?.uuid && !releaseHome) {
      await new Promise<void>((resolve) => {
        releaseHome = resolve
      })
    }
    await serveNodes(route, body)
  })
  await login(page, `/instance/${id}`)
  await expect(page.getByText('direct-detail', { exact: true })).toBeVisible()
  await page.getByRole('button', { name: '返回节点列表' }).click()
  try {
    await expect(page.getByText('正在加载节点列表')).toBeVisible()
    await expect(page.getByTestId('node-card')).toHaveCount(0)
    await expect(page.getByText('在线节点', { exact: true })).toHaveCount(0)
    await expect.poll(() => Boolean(releaseHome)).toBe(true)
  }
  finally {
    releaseHome?.()
  }
  await expect(page.getByRole('link', { name: '查看 saved-group-node 节点详情' })).toBeVisible()
  await expect(page.getByRole('link', { name: '查看 direct-detail 节点详情' })).toHaveCount(0)
  if (await page.evaluate(() => innerWidth <= 640))
    await page.getByRole('button', { name: /资源与费用/ }).click()
  await expect(page.getByRole('button', { name: '查看剩余价值详情' })).toContainText('USD')
  expect(await page.evaluate(() => [
    localStorage.getItem('nodeSelectedGroup'),
    localStorage.getItem('fin_currency'),
  ])).toEqual(['Retained', 'EUR'])
})

test('an uncached detail shows progress, offers retry on failure and confirms a missing node', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name === 'mobile-chromium', 'Desktop-only non-responsive test')
  const id = '00000000-0000-4000-8000-000000000400'
  let finish: (() => void) | undefined
  let attempts = 0
  await page.route('**/api/rpc2', async (route) => {
    const body = route.request().postDataJSON()
    if (body.method !== 'common:getDashboard' || body.params?.uuid !== id) {
      await route.continue()
      return
    }
    attempts++
    if (attempts === 1) {
      await new Promise<void>((resolve) => {
        finish = resolve
      })
      await route.fulfill({ status: 503 })
      return
    }
    await route.fulfill({
      json: {
        jsonrpc: '2.0',
        id: body.id,
        result: {
          probe_window: { start: 0, width: 60_000 },
          clients: {},
          statuses: {},
        },
      },
    })
  })
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.dataUpdateInterval = 300
    await route.fulfill({ response, json: payload })
  })
  await login(page, `/instance/${id}`)
  try {
    await expect(page.getByRole('status').filter({ hasText: '正在加载节点详情' })).toBeVisible()
    await expect(page.getByText('节点不存在或已被删除')).toHaveCount(0)
    await expect.poll(() => Boolean(finish)).toBe(true)
  }
  finally {
    finish?.()
  }
  await expect(page.getByText('节点详情加载失败')).toBeVisible()
  await expect(page.getByText('节点不存在或已被删除')).toHaveCount(0)
  await page.getByRole('button', { name: '重试', exact: true }).click()
  await expect(page.getByText('节点不存在或已被删除')).toBeVisible()
  expect(attempts).toBe(2)
})

test('home expiring summary collapses by default, filters windows, handles Escape focus, and stays accessible', async ({ page }, testInfo) => {
  const dayMs = 86_400_000
  const now = Date.now()
  const nowIso = new Date(now).toISOString()

  function makeSyntheticClient(overrides: Partial<WireClient> & { uuid: string, name: string }): WireClient {
    return {
      cpu_name: 'Synthetic vCPU',
      virtualization: 'kvm',
      arch: 'x86_64',
      cpu_cores: 2,
      os: 'Linux',
      kernel_version: '6.8.0',
      region: 'SG',
      public_remark: '',
      mem_total: 2 * 1024 ** 3,
      swap_total: 0,
      disk_total: 40 * 1024 ** 3,
      weight: 1,
      price: 12,
      billing_cycle: 30,
      auto_renewal: false,
      currency: 'USD',
      expired_at: '',
      group: 'Expiry',
      tags: '',
      hidden: false,
      traffic_limit: 0,
      traffic_limit_type: 'sum',
      created_at: nowIso,
      updated_at: nowIso,
      ...overrides,
    }
  }

  function makeOnlineStatus(): NodeStatus {
    return {
      time: nowIso,
      cpu: 12,
      gpu: null,
      ram: 512 * 1024 ** 2,
      swap: 0,
      load: 0.2,
      load5: 0.15,
      load15: 0.1,
      temp: null,
      disk: 4 * 1024 ** 3,
      net_in: 128,
      net_out: 256,
      net_total_up: 1024,
      net_total_down: 2048,
      process: 64,
      connections: 12,
      connections_udp: 2,
      online: true,
      uptime: 3600,
    }
  }

  const manual3dId = '00000000-0000-4000-8000-000000000435'
  const manual5dId = '00000000-0000-4000-8000-000000000436'
  const auto10dId = '00000000-0000-4000-8000-000000000437'
  const manual12dId = '00000000-0000-4000-8000-000000000438'
  const manual20dId = '00000000-0000-4000-8000-000000000439'
  const oldExpiredId = '00000000-0000-4000-8000-000000000440'

  const clients: Record<string, WireClient> = {
    [manual3dId]: makeSyntheticClient({
      uuid: manual3dId,
      name: 'expiring-manual-3d',
      region: 'SG',
      weight: 1,
      price: 12,
      auto_renewal: false,
      expired_at: new Date(now + 3 * dayMs).toISOString(),
      expiry_estimated: true,
    }),
    [manual5dId]: makeSyntheticClient({
      uuid: manual5dId,
      name: 'expiring-manual-5d',
      region: 'HK',
      weight: 2,
      price: 15,
      auto_renewal: false,
      expired_at: new Date(now + 5 * dayMs).toISOString(),
    }),
    [auto10dId]: makeSyntheticClient({
      uuid: auto10dId,
      name: 'expiring-auto-10d',
      region: 'JP',
      weight: 3,
      price: 18,
      auto_renewal: true,
      expired_at: new Date(now + 10 * dayMs).toISOString(),
    }),
    [manual12dId]: makeSyntheticClient({
      uuid: manual12dId,
      name: 'expiring-manual-12d',
      region: 'US',
      weight: 4,
      price: 22,
      auto_renewal: false,
      expired_at: new Date(now + 12 * dayMs).toISOString(),
    }),
    [manual20dId]: makeSyntheticClient({
      uuid: manual20dId,
      name: 'expiring-manual-20d',
      region: 'NL',
      weight: 5,
      price: 25,
      auto_renewal: false,
      expired_at: new Date(now + 20 * dayMs).toISOString(),
    }),
    [oldExpiredId]: makeSyntheticClient({
      uuid: oldExpiredId,
      name: 'expired-old-45d',
      region: 'DE',
      weight: 6,
      price: 9,
      auto_renewal: false,
      expired_at: new Date(now - 45 * dayMs).toISOString(),
    }),
  }

  const statuses: Record<string, NodeStatus> = {
    [manual3dId]: makeOnlineStatus(),
    [manual5dId]: makeOnlineStatus(),
    [auto10dId]: makeOnlineStatus(),
    [manual12dId]: makeOnlineStatus(),
    [manual20dId]: makeOnlineStatus(),
    [oldExpiredId]: makeOnlineStatus(),
  }

  await page.route('**/api/rpc2', async (route) => {
    const body = route.request().postDataJSON() as { id?: number, method?: string } | null
    if (body?.method === 'common:getDashboard') {
      await route.fulfill({
        json: {
          jsonrpc: '2.0',
          id: body.id,
          result: {
            probe_window: { start: 0, width: 60_000 },
            clients,
            statuses,
          },
        },
      })
      return
    }
    if (body?.method === 'common:getNodesLatestStatus') {
      await route.fulfill({
        json: {
          jsonrpc: '2.0',
          id: body.id,
          result: statuses,
        },
      })
      return
    }
    await route.continue()
  })

  await login(page)

  const trigger = page.getByRole('button', { name: /即将到期 · \d+ 个节点/ })
  await expect(trigger).toBeVisible({ timeout: 20_000 })
  await expect(trigger).toHaveAttribute('aria-expanded', 'false')
  await expect(trigger).toContainText('即将到期 · 5 个节点')
  await expect(trigger).toContainText('expiring-manual-3d')

  const drawer = page.getByRole('region', { name: '即将到期节点列表' })
  await expect(drawer).toHaveCount(0)

  await trigger.focus()
  await trigger.press('Enter')
  await expect(trigger).toHaveAttribute('aria-expanded', 'true')
  await expect(drawer).toBeVisible()
  await expect(drawer.getByRole('link')).toHaveCount(4)
  await expect(drawer.getByRole('link', { name: /expiring-manual-3d/ })).toBeVisible()
  await expect(drawer.getByRole('link', { name: /expiring-manual-5d/ })).toBeVisible()
  await expect(drawer.getByRole('link', { name: /expiring-auto-10d/ })).toBeVisible()
  await expect(drawer.getByRole('link', { name: /expiring-manual-12d/ })).toBeVisible()
  await expect(drawer.getByRole('link', { name: /expiring-manual-20d/ })).toHaveCount(0)
  await expect(drawer.getByRole('link', { name: /expired-old-45d/ })).toHaveCount(0)

  const expandMore = drawer.getByRole('button', { name: '展开其余 1 个 ›', exact: true })
  await expect(expandMore).toBeVisible()
  await expect(expandMore).toHaveAttribute('aria-expanded', 'false')

  await page.keyboard.press('Escape')
  await expect(trigger).toHaveAttribute('aria-expanded', 'false')
  await expect(drawer).toHaveCount(0)
  await expect(trigger).toBeFocused()

  await trigger.click()
  await expect(drawer).toBeVisible()

  async function assertEstimatedDateAndPriceFit(): Promise<void> {
    const firstRow = drawer.getByRole('link', { name: /expiring-manual-3d/ })
    const dateCell = firstRow.locator('.cell-date')
    const priceCell = firstRow.locator('.cell-price')
    await expect(dateCell).toContainText('（推算）')
    await expect(priceCell).toBeVisible()

    const metrics = await firstRow.evaluate((row) => {
      const dateEl = row.querySelector<HTMLElement>('.cell-date')
      const priceEl = row.querySelector<HTMLElement>('.cell-price')
      if (!dateEl || !priceEl)
        return null
      const dateRect = dateEl.getBoundingClientRect()
      const priceRect = priceEl.getBoundingClientRect()
      return {
        date: {
          left: dateRect.left,
          right: dateRect.right,
          top: dateRect.top,
          bottom: dateRect.bottom,
          scrollWidth: dateEl.scrollWidth,
          clientWidth: dateEl.clientWidth,
        },
        price: {
          left: priceRect.left,
          right: priceRect.right,
          top: priceRect.top,
          bottom: priceRect.bottom,
          scrollWidth: priceEl.scrollWidth,
          clientWidth: priceEl.clientWidth,
        },
      }
    })

    expect(metrics).not.toBeNull()
    if (metrics) {
      expect(metrics.date.clientWidth).toBeGreaterThan(0)
      expect(metrics.price.clientWidth).toBeGreaterThan(0)
      const overlapsX = metrics.date.left < metrics.price.right && metrics.price.left < metrics.date.right
      const overlapsY = metrics.date.top < metrics.price.bottom && metrics.price.top < metrics.date.bottom
      expect(overlapsX && overlapsY).toBe(false)
      expect(metrics.date.scrollWidth).toBeLessThanOrEqual(metrics.date.clientWidth + 1)
      expect(metrics.price.scrollWidth).toBeLessThanOrEqual(metrics.price.clientWidth + 1)
    }
  }

  await expandMore.focus()
  await expandMore.press('Enter')
  const fifthRow = drawer.getByRole('link', { name: /expiring-manual-20d/ })
  await expect(fifthRow).toBeVisible()
  await expect(fifthRow).toBeFocused()
  await expect(drawer.getByRole('link')).toHaveCount(5)

  const collapseMore = drawer.getByRole('button', { name: '收起多余项', exact: true })
  await expect(collapseMore).toBeVisible()
  await expect(collapseMore).toHaveAttribute('aria-expanded', 'true')

  const accessibility = await new AxeBuilder({ page }).disableRules(['color-contrast']).analyze()
  expect(accessibility.violations.filter(({ impact }) => impact === 'serious' || impact === 'critical')).toEqual([])

  await collapseMore.focus()
  await collapseMore.press('Enter')
  await expect(drawer.getByRole('link')).toHaveCount(4)
  await expect(fifthRow).toHaveCount(0)
  await expect(expandMore).toBeVisible()
  await expect(expandMore).toHaveAttribute('aria-expanded', 'false')
  await expect(expandMore).toBeFocused()

  if (testInfo.project.name === 'desktop-chromium') {
    const originalViewport = page.viewportSize()
    try {
      for (const viewport of [
        { width: 641, height: 900 },
        { width: 769, height: 900 },
      ]) {
        await page.setViewportSize(viewport)
        await assertEstimatedDateAndPriceFit()
      }
    }
    finally {
      if (originalViewport)
        await page.setViewportSize(originalViewport)
    }
  }
  else {
    await assertEstimatedDateAndPriceFit()
  }

  await expandMore.click()
  await expect(drawer.getByRole('link')).toHaveCount(5)
  await expect(fifthRow).toBeVisible()
  await expect(collapseMore).toHaveAttribute('aria-expanded', 'true')

  const windowGroup = drawer.getByRole('group', { name: '到期时间窗口' })
  const window7 = windowGroup.getByRole('button', { name: '7天', exact: true })
  const window30 = windowGroup.getByRole('button', { name: '30天', exact: true })
  const manualOnly = drawer.getByRole('button', { name: '仅手动续费', exact: true })

  await window7.click()
  await expect(window7).toHaveAttribute('aria-pressed', 'true')
  await expect(trigger).toContainText('即将到期 · 2 个节点')
  await expect(drawer.getByRole('link')).toHaveCount(2)
  await expect(drawer.getByRole('link', { name: /expiring-manual-3d/ })).toBeVisible()
  await expect(drawer.getByRole('link', { name: /expiring-manual-5d/ })).toBeVisible()
  await expect(drawer.getByRole('link', { name: /expiring-auto-10d/ })).toHaveCount(0)

  await window30.click()
  await expect(window30).toHaveAttribute('aria-pressed', 'true')
  await expect(trigger).toContainText('即将到期 · 5 个节点')
  await expect(drawer.getByRole('link')).toHaveCount(4)
  await expect(fifthRow).toHaveCount(0)
  await expect(expandMore).toBeVisible()
  await expect(expandMore).toHaveAttribute('aria-expanded', 'false')

  await manualOnly.click()
  await expect(manualOnly).toHaveAttribute('aria-pressed', 'true')
  await expect(trigger).toContainText('即将到期 · 4 个节点')
  await expect(drawer.getByRole('link')).toHaveCount(4)
  await expect(drawer.getByRole('link', { name: /expiring-auto-10d/ })).toHaveCount(0)
  await expect(fifthRow).toBeVisible()

  await manualOnly.focus()
  await page.keyboard.press('Escape')
  await expect(trigger).toHaveAttribute('aria-expanded', 'false')
  await expect(drawer).toHaveCount(0)
  await expect(trigger).toBeFocused()
})

test('instance detail transitions same node across selected_traffic states and skips IP refresh when lookup is disabled', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name === 'mobile-chromium', 'Desktop-only non-responsive test')
  const nodeId = '00000000-0000-4000-8000-000000000511'
  const trafficFrames: SelectedTraffic[] = [
    {
      source: 'local',
      status: 'ready',
      used_bytes: 12,
      limit_bytes: 32,
      up_bytes: 4,
      down_bytes: 8,
      percentage: 37.5,
    },
    {
      source: 'local',
      status: 'no_data',
      used_bytes: null,
      limit_bytes: 32,
      up_bytes: null,
      down_bytes: null,
      percentage: null,
    },
    {
      source: 'local',
      status: 'no_data',
      used_bytes: null,
      limit_bytes: 0,
      up_bytes: null,
      down_bytes: null,
      percentage: null,
    },
    {
      source: 'local',
      status: 'unlimited',
      used_bytes: 12,
      limit_bytes: 0,
      up_bytes: 4,
      down_bytes: 8,
      percentage: null,
    },
  ]
  let frame = 0
  let routeCheckCalls = 0
  let ipInfoRefreshCalls = 0

  const serveNodes = createSyntheticNodeRpc([
    {
      uuid: nodeId,
      name: 'traffic-flow-node',
      region: 'SG',
      ipv4: '198.51.100.51',
      ip_scores: undefined,
      ip_unlock_capability: 'pending',
      return_route_capability: 'ready',
      traffic_limit: 32,
      selected_traffic: undefined,
    },
  ], undefined, (_uuid, status) => ({
    ...status,
    online: true,
    net_total_up: 0,
    net_total_down: 0,
    selected_traffic: trafficFrames[frame],
  }))

  await page.clock.install()
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.dataUpdateInterval = 3
    await route.fulfill({ response, json: payload })
  })
  await page.route(`**/api/admin/nodes/${nodeId}/return-routes/check`, async (route) => {
    routeCheckCalls += 1
    await route.fulfill({
      json: {
        return_routes: [],
        return_route_checks: [],
        return_route_capability: 'ready',
      },
    })
  })
  await page.route('**/api/admin/ip-info/v1/refresh', async (route) => {
    ipInfoRefreshCalls += 1
    await route.fulfill({
      status: 400,
      json: { error: 'IP information is disabled' },
    })
  })
  await page.route('**/api/rpc2', route => serveNodes(route, route.request().postDataJSON()))

  await login(page, `/instance/${nodeId}`)
  await expect(page.getByTestId('detail-traffic-usage')).toHaveText('12 B / 32B')
  await expect(page.getByTestId('detail-traffic-direction')).toHaveText('4 B / 8 B')
  await expect(page.getByTestId('detail-traffic-progress')).toHaveCount(1)
  await expect(page.getByTestId('detail-traffic-status')).toHaveCount(0)

  await page.getByRole('button', { name: /traffic-flow-node IPv4 IP 评分 .*查看详情/ }).click()
  const ipDialog = page.getByRole('dialog', { name: 'IP 质量' })
  await expect(ipDialog).toBeVisible()
  await expect(ipDialog.getByRole('button', { name: '更新评分' })).toBeDisabled()
  await expect(ipDialog.getByRole('button', { name: '检测解锁' })).toBeDisabled()
  await expect(ipDialog).toContainText('IP 信息查询未启用')
  await expect(ipDialog).toContainText('等待探针上报能力')
  await page.keyboard.press('Escape')

  const detectButton = page.getByRole('button', { name: 'traffic-flow-node 检测 IPv4 网络质量' })
  await detectButton.click()
  await expect.poll(() => routeCheckCalls).toBe(1)
  await expect(detectButton).toBeEnabled()
  expect(ipInfoRefreshCalls).toBe(0)
  await expect(page.getByText('IP 评分暂未更新')).toHaveCount(0)

  frame = 1
  await page.clock.fastForward(3000)
  await expect(page.getByTestId('detail-traffic-usage')).toHaveText('暂无用量 / 32B')
  await expect(page.getByTestId('detail-traffic-usage')).not.toHaveText('0 B / 32B')
  await expect(page.getByTestId('detail-traffic-direction')).toHaveText('-- / --')
  await expect(page.getByTestId('detail-traffic-progress')).toHaveCount(0)
  await expect(page.getByTestId('detail-traffic-status')).toHaveText('尚无本周期本地采样')

  frame = 2
  await page.clock.fastForward(3000)
  await expect(page.getByTestId('detail-traffic-usage')).toHaveText('暂无用量 / ∞')
  await expect(page.getByTestId('detail-traffic-direction')).toHaveText('-- / --')
  await expect(page.getByTestId('detail-traffic-progress')).toHaveCount(0)
  await expect(page.getByTestId('detail-traffic-status')).toHaveText('尚无本周期本地采样')

  frame = 3
  await page.clock.fastForward(3000)
  await expect(page.getByTestId('detail-traffic-usage')).toHaveText('12 B / ∞')
  await expect(page.getByTestId('detail-traffic-direction')).toHaveText('4 B / 8 B')
  await expect(page.getByTestId('detail-traffic-progress')).toHaveCount(0)
  await expect(page.getByTestId('detail-traffic-status')).toHaveText('本地未设额度')
})
