import { Buffer } from 'node:buffer'
import { readFile } from 'node:fs/promises'
import AxeBuilder from '@axe-core/playwright'
import { expect, test } from '@playwright/test'
import { login } from './auth'
import { createSyntheticNodeRpc } from './synthetic-node-rpc'

test('real Agent is visible through the Emerald card, list, search, detail, and history flow', async ({ page }, testInfo) => {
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
  await expect(page.getByTestId('node-card-grid')).toHaveClass(/auto-rows-fr/)
  await expect(card).toContainText('e2e-node')
  await expect(card.locator(':scope > div:first-child > div:first-child')).toHaveText('e2e-node')
  await expect(card.getByLabel(/^最近 .+的平均延迟与探测结果，每格约 \d+ 分钟$/)).toBeVisible()
  await expect(card.getByText('节点互测', { exact: true })).toHaveCount(1)
  await expect(card.locator('.grid.grid-cols-2 > div').nth(3).locator('.truncate').first()).toHaveCSS('white-space', 'nowrap')
  const flag = card.getByRole('img', { name: 'SG', exact: true })
  await expect(flag).toHaveAttribute('src', '/assets/flags/sg.svg')
  await expect.poll(() => flag.evaluate(image => (image as HTMLImageElement).naturalWidth)).toBeGreaterThan(0)

  // Color contrast tuning is tracked separately from #304 structural semantics.
  const cardAccessibility = await new AxeBuilder({ page }).disableRules(['color-contrast']).analyze()
  expect(cardAccessibility.violations.filter(({ impact }) => impact === 'serious' || impact === 'critical')).toEqual([])

  await card.getByRole('button', { name: /^e2e-node .+ 延迟$/ }).first().click()
  await expect(page.getByRole('dialog', { name: /e2e-node 延迟/ })).toBeVisible()
  await expect(page).toHaveURL('/')
  await page.keyboard.press('Escape')
  await expect(page.getByRole('dialog', { name: /e2e-node 延迟/ })).toBeHidden()

  const cardScreenshot = testInfo.outputPath('node-card.png')
  await page.screenshot({ path: cardScreenshot, fullPage: true })
  await testInfo.attach('node-card', { path: cardScreenshot, contentType: 'image/png' })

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
  await expect(page.getByText('节点互测', { exact: true })).toBeVisible()
  await expect(page.getByText(/查看最近 .* 个采样点的数据表/)).toHaveCount(0)

  const accessibility = await new AxeBuilder({ page }).analyze()
  const seriousViolations = accessibility.violations.filter(({ impact }) =>
    impact === 'serious' || impact === 'critical',
  )
  expect(seriousViolations).toEqual([])
  expect(consoleErrors).toEqual([])
  const detailScreenshot = testInfo.outputPath('node-detail.png')
  await page.screenshot({ path: detailScreenshot, fullPage: true })
  await testInfo.attach('node-detail', { path: detailScreenshot, contentType: 'image/png' })

  await page.getByRole('button', { name: '返回节点列表' }).click()
  await expect(page).toHaveURL('/')
  await page.getByRole('button', { name: '卡片视图' }).click()
  const returnedCardLink = page.getByRole('link', { name: '查看 e2e-node 节点详情' })
  await expect(returnedCardLink).toBeVisible()
  await returnedCardLink.focus()
  await returnedCardLink.press('Enter')
  await expect(page).toHaveURL(/\/instance\/[0-9a-f-]+$/)
})

test('the first failed connection recovers without reloading the page', async ({ page }) => {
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

test('Emerald maps mode renders the bundled world map with node counts', async ({ page }) => {
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.theme_settings = {
      ...payload.data.theme_settings,
      earthViewMode: 'maps',
    }
    await route.fulfill({ response, json: payload })
  })

  await login(page)
  if (await page.evaluate(() => innerWidth <= 640))
    await page.getByRole('button', { name: /地区流量/ }).click()
  const map = page.getByTestId('earth-map')
  await expect(map).toBeVisible()
  await expect(map).toHaveAttribute('aria-label', /世界地图：共 \d+ 个节点，在线 \d+ 个，离线 \d+ 个/)
  if (await page.evaluate(() => innerWidth <= 640)) {
    await expect(map.getByLabel('地区上下行速率')).toBeVisible()
    await expect(map.locator('canvas')).toHaveCount(0)
  }
  else {
    await expect(map.locator('canvas')).toBeVisible()
  }
  const asset = await page.request.get('/maps/world.json')
  expect(asset.ok()).toBe(true)
})

test('home rates, capacity, local traffic usage and peer availability follow the same fast poll', async ({ page }) => {
  const source = '00000000-0000-4000-8000-000000000401'
  const neighbor = '00000000-0000-4000-8000-000000000402'
  const peer = '00000000-0000-4000-8000-000000000403'
  const japanIds = [
    '00000000-0000-4000-8000-000000000404',
    '00000000-0000-4000-8000-000000000405',
  ]
  const now = Date.now()
  let frame = 0
  const serveNodes = createSyntheticNodeRpc([
    {
      uuid: source,
      name: 'frame-source',
      region: 'SG',
      group: 'Frame',
      peer_latency: {
        node_id: peer,
        name: 'frame-peer',
        kind: 'tcp',
        family: 4,
        status: 'ready',
        latency_ms: 17,
        expires_at_unix_ms: now + 600_000,
      },
    },
    {
      uuid: neighbor,
      name: 'frame-neighbor',
      region: 'SG',
      group: 'Frame',
    },
    {
      uuid: peer,
      name: 'frame-peer',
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
    if (uuid === peer)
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
        last_success_unix_ms: null,
        reset_at: null,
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
    payload.data.theme_settings = { ...payload.data.theme_settings, earthViewMode: 'maps', dataUpdateInterval: 3 }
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
  await expect(page.getByRole('link', { name: '查看 frame-peer 节点详情' })).toHaveCount(0)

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
        peer: value(card?.querySelector('[data-testid="peer-latency"]'))?.replace(/\s/g, ''),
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
    peer: '节点互测frame-peerTCP17ms',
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
      peer: '节点互测暂无有效结果',
    })
  }
})

test('the retired network quality URL redirects to the dashboard', async ({ page }) => {
  await login(page)
  await page.goto('/network-quality')
  await expect(page).toHaveURL('/')
  await expect(page.getByRole('banner').getByRole('button', { name: '网络质量', exact: true })).toHaveCount(0)
  await expect(page.getByRole('link', { name: '查看 e2e-node 节点详情' })).toBeVisible({ timeout: 20_000 })
})

test('instance history uses the six shared ranges regardless of full retention', async ({ page }) => {
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.ping_record_preserve_time = 2400
    await route.fulfill({ response, json: payload })
  })
  await login(page)
  await page.getByRole('link', { name: '查看 e2e-node 节点详情' }).click()
  const ranges = page.getByRole('tablist', { name: '历史图表时间范围' })
  await expect(ranges.getByRole('tab')).toHaveText(['1h', '6h', '12h', '1d', '3d', '7d'])
})

test('the detail history range drives resource, carrier and directional peer charts', async ({ page }) => {
  const peer = '00000000-0000-4000-8000-000000000042'
  await page.route('**/api/v1/nodes/*/peer-latency', route => route.fulfill({
    json: [
      {
        node_id: peer,
        name: 'Test peer',
        family: 4,
        kind: 'icmp',
        status: 'ready',
        latency_ms: 12,
      },
    ],
  }))
  await page.route('**/api/v1/nodes/*/peer-latency/history?*', (route) => {
    const hours = Number(new URL(route.request().url()).searchParams.get('hours'))
    const end = Date.now()
    const width = hours === 24
      ? 900_000
      : 300_000
    return route.fulfill({
      json: {
        start_unix_ms: end - hours * 3_600_000,
        end_unix_ms: end,
        bucket_ms: width,
        points: [4, 6].map(family => ({
          bucket_unix_ms: Math.floor(end / width) * width,
          family,
          kind: 'icmp',
          latency_ms: family === 4
            ? 12
            : null,
          successes: family === 4
            ? 4
            : 0,
          timeouts: 0,
          failures: 0,
          unavailable: family === 4
            ? 0
            : 1,
        })),
      },
    })
  })
  await login(page)
  await page.getByRole('link', { name: '查看 e2e-node 节点详情' }).click()
  await expect(page.getByLabel('互测对端节点')).toContainText('Test peer')
  await expect(page.getByText('0%', { exact: true })).toBeVisible()
  await expect(page.getByText('无有效样本', { exact: true })).toBeVisible()

  const peerRequest = page.waitForRequest(req => req.url().includes('/peer-latency/history?')
    && new URL(req.url()).searchParams.get('hours') === '6'
    && new URL(req.url()).searchParams.get('peer') === peer)
  const carrierRequest = page.waitForRequest((req) => {
    const url = new URL(req.url())
    return /\/api\/v1\/nodes\/[^/]+\/probes$/.test(url.pathname) && url.searchParams.get('hours') === '6'
  })
  const loadRequest = page.waitForRequest((req) => {
    if (!req.url().endsWith('/api/rpc2'))
      return false
    const request = req.postDataJSON()
    return request?.method === 'common:getRecords' && request.params?.type === 'load' && request.params?.hours === 6
  })
  const ranges = page.getByRole('tablist', { name: '历史图表时间范围' })
  await ranges.getByRole('tab', { name: '6h', exact: true }).click()
  await Promise.all([peerRequest, carrierRequest, loadRequest])
  await expect(page.getByTestId('peer-history-resolution')).toHaveText('按5 分钟汇总')

  const dayHistory = page.waitForResponse((response) => {
    const url = new URL(response.url())
    return url.pathname.endsWith('/peer-latency/history') && url.searchParams.get('hours') === '24'
  })
  const dayTab = ranges.getByRole('tab', { name: '1d', exact: true })
  await dayTab.click()
  await expect(dayTab).toHaveAttribute('data-state', 'active')
  const response = await dayHistory
  expect(response.ok()).toBe(true)
  expect((await response.json()).bucket_ms).toBe(900_000)
  await expect(page.getByTestId('peer-history-resolution')).toHaveText('按15 分钟汇总')
  await expect(page.getByText(/查看最近.+(条记录|个采样点的数据表)/)).toHaveCount(0)
})

test('minute history displays counted failures and exact statistics on desktop and mobile', async ({ page }) => {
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
  await expect(page.getByText(/查看最近 .* 条记录/)).toHaveCount(0)
  expect(errors).toEqual([])
})

test('probe history honors Emerald chart defaults and retained range', async ({ page }) => {
  let retentionHours = 168
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.ping_record_preserve_time = retentionHours
    payload.data.theme_settings = {
      ...payload.data.theme_settings,
      pingChartDefaultHours: 72,
      pingChartLayout: 'split',
      pingChartAutoRefresh: false,
    }
    await route.fulfill({ response, json: payload })
  })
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
        range_start_unix_ms: Date.now() - 72 * 3_600_000,
        range_end_unix_ms: Date.now(),
      },
    })
  })
  await login(page)
  await page.getByRole('link', { name: '查看 e2e-node 节点详情' }).click()
  const ranges = page.getByRole('tablist', { name: '历史图表时间范围' })
  await expect(ranges.getByRole('tab')).toHaveText(['1h', '6h', '12h', '1d', '3d', '7d'])
  await expect(ranges.getByRole('tab', { name: '3d' })).toHaveAttribute('data-state', 'active')
  await page.getByText('图表选项与导出', { exact: true }).click()
  await expect(page.getByRole('group', { name: '图表布局' }).getByRole('button', { name: '分图' })).toHaveAttribute('aria-pressed', 'true')
  await expect(page.getByRole('button', { name: '自动刷新' })).toBeVisible()
  await expect.poll(() => requests.length).toBe(1)
  expect(requests[0]).toContain('hours=72')

  retentionHours = 24
  await page.reload()
  await expect(ranges.getByRole('tab')).toHaveText(['1h', '6h', '12h', '1d', '3d', '7d'])
  await expect(ranges.getByRole('tab', { name: '1h' })).toHaveAttribute('data-state', 'active')
  await expect.poll(() => requests.length).toBe(2)
  expect(requests[1]).toContain('hours=1')
})

test('probe history does not leave stale metrics visible after refresh fails', async ({ page }) => {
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
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.theme_settings = {
      ...payload.data.theme_settings,
      pingTaskColors: { 'e2e-probe': '#123456', 'e2e-probe-2': 'invalid' },
    }
    await route.fulfill({ response, json: payload })
  })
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
  const taskColors = analysis.locator('span[style*="background-color"]')
  await expect(taskColors.nth(0)).toHaveCSS('background-color', 'rgb(18, 52, 86)')
  await expect(taskColors.nth(1)).toHaveCSS('background-color', 'rgb(245, 158, 11)')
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
  await expect.poll(() => chart.evaluate(element => Math.round(element.getBoundingClientRect().height))).toBe(testInfo.project.name === 'mobile-chromium'
    ? 328
    : 392)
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
  await expect(page.getByText('延迟与丢包率汇总', { exact: true })).toHaveCount(0)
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

test('probe auto-refresh pauses without blocking range changes or manual refresh', async ({ page }) => {
  await page.clock.install()
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.theme_settings = { ...payload.data.theme_settings, pingChartRefreshInterval: 10 }
    await route.fulfill({ response, json: payload })
  })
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
  await page.clock.runFor(9_000)
  expect(requests).toHaveLength(1)
  await page.clock.runFor(2_000)
  await expect.poll(() => requests.length).toBe(2)
  await pause.click()
  const resume = page.getByRole('button', { name: '自动刷新' })
  await expect(resume).toBeVisible()
  await expect(resume.locator('svg')).toHaveCount(1)
  await page.clock.runFor(11_000)
  expect(requests).toHaveLength(2)

  await page.getByRole('tablist', { name: '历史图表时间范围' }).getByRole('tab', { name: '6h' }).click()
  await expect.poll(() => requests.length).toBe(3)
  expect(requests[2]).toContain('hours=6')
  await page.getByRole('button', { name: '立即刷新' }).click()
  await expect.poll(() => requests.length).toBe(4)
  await page.clock.runFor(11_000)
  expect(requests).toHaveLength(4)

  await resume.click()
  expect(requests).toHaveLength(4)
  await expect(page.getByRole('button', { name: '立即刷新' })).toBeEnabled()
  await page.clock.runFor(9_000)
  expect(requests).toHaveLength(4)
  await page.clock.runFor(2_000)
  await expect.poll(() => requests.length).toBe(5)
  await page.evaluate(() => Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' }))
  await page.clock.runFor(11_000)
  expect(requests).toHaveLength(5)
  await page.evaluate(() => Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' }))
  await page.clock.runFor(11_000)
  await expect.poll(() => requests.length).toBe(6)
})

test('homepage search matches public_remark while keeping optional remark compatibility', async ({ page }) => {
  const serveNodes = createSyntheticNodeRpc([
    {
      uuid: '00000000-0000-4000-8000-000000000317',
      name: 'public-remark-node',
      region: 'JP',
      os: 'linux',
      group: '',
      tags: '',
      public_remark: 'LineOne\nAlpha-Core Public Note',
    },
    {
      uuid: '00000000-0000-4000-8000-000000000318',
      name: 'legacy-remark-node',
      region: 'JP',
      os: 'linux',
      group: '',
      tags: '',
      public_remark: '',
      remark: 'Beta-Legacy Note',
    },
  ], (template) => {
    template.public_remark = ''
    delete template.remark
  })
  await page.route('**/api/rpc2', route => serveNodes(route, route.request().postDataJSON()))

  await login(page)
  const baseNode = page.getByText('e2e-node', { exact: true })
  const publicNode = page.getByText('public-remark-node', { exact: true })
  const legacyNode = page.getByText('legacy-remark-node', { exact: true })
  await expect(baseNode).toBeVisible({ timeout: 20_000 })
  await expect(publicNode).toBeVisible()
  await expect(legacyNode).toBeVisible()

  const search = page.getByRole('textbox', { name: '搜索节点' })
  await search.fill('alpha-core')
  await expect(publicNode).toBeVisible()
  await expect(legacyNode).toBeHidden()
  await expect(baseNode).toBeHidden()

  await search.fill('LINEONE')
  await expect(publicNode).toBeVisible()
  await expect(legacyNode).toBeHidden()

  await search.fill('beta-legacy')
  await expect(legacyNode).toBeVisible()
  await expect(publicNode).toBeHidden()
  await expect(baseNode).toBeHidden()

  await search.fill('   ')
  await expect(baseNode).toBeVisible()
  await expect(publicNode).toBeVisible()
  await expect(legacyNode).toBeVisible()

  await search.fill('unmatched-remark-query')
  await expect(page.getByText('暂无节点')).toBeVisible()
})

test('returning from a direct detail waits for home members and preserves saved group and currency', async ({ page }) => {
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

test('an uncached detail shows progress, offers retry on failure and confirms a missing node', async ({ page }) => {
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
        result: { clients: {}, statuses: {} },
      },
    })
  })
  await page.route('**/api/public', async (route) => {
    const response = await route.fetch()
    const payload = await response.json()
    payload.data.theme_settings = { ...payload.data.theme_settings, dataUpdateInterval: 300 }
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
