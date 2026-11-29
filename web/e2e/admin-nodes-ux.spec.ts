import { expect, test } from '@playwright/test'
import { login, waitForNode } from './auth'

function buildSyntheticNodes(baseNode: Record<string, unknown>, extraCount = 0) {
  const core = [
    {
      ...baseNode,
      id: 'aa112233-0000-0000-0000-000000000001',
      name: 'Alpha SG',
      region: 'SG',
      group: 'Asia',
      hidden: false,
      disabled: false,
      traffic_source: 'local',
      public_remark: 'Primary Singapore edge',
    },
    {
      ...baseNode,
      id: 'bb445566-0000-0000-0000-000000000002',
      name: 'Beta JP',
      region: 'JP',
      group: 'Asia',
      hidden: true,
      disabled: false,
      traffic_source: 'local',
      public_remark: 'Hidden Tokyo staging',
    },
    {
      ...baseNode,
      id: 'cc778899-0000-0000-0000-000000000003',
      name: 'Gamma US',
      region: 'US',
      group: 'Americas',
      hidden: false,
      disabled: true,
      traffic_source: 'provider',
      public_remark: 'Provider metered relay',
    },
  ]
  const extras = Array.from({ length: extraCount }, (_, index) => ({
    ...baseNode,
    id: `dd${String(index + 10).padStart(6, '0')}-0000-0000-0000-000000000000`,
    name: `Scroll Node ${index + 1}`,
    region: 'EU',
    group: 'Europe',
    hidden: false,
    disabled: false,
    traffic_source: 'provider',
    public_remark: `Synthetic list item ${index + 1}`,
  }))
  return [
    ...core,
    ...extras,
  ]
}

test('node management supports searchable/filterable workflows, context restoration, aligned 44px controls, and no narrow overflow', async ({ page }) => {
  await login(page, '/admin')
  await waitForNode(page.request)
  const initialState = await (await page.request.get('/api/admin/state')).json()
  const nodes = buildSyntheticNodes(initialState.nodes[0], 14)
  let failNextStateRefresh = false

  await page.route('**/api/admin/state', async (route) => {
    if (failNextStateRefresh) {
      failNextStateRefresh = false
      await route.fulfill({
        status: 503,
        json: { error: 'Synthetic save refresh failure' },
      })
      return
    }
    await route.fulfill({
      json: {
        ...initialState,
        nodes,
      },
    })
  })
  await page.route('**/api/admin/nodes/*', async (route) => {
    const body = route.request().postDataJSON()
    const idx = nodes.findIndex(item => item.id === body.id)
    if (idx >= 0) {
      nodes[idx] = {
        ...nodes[idx],
        ...body,
      }
    }
    await route.fulfill({
      json: { ok: true },
    })
  })

  await page.goto('/admin?section=nodes')
  const isDesktop = await page.evaluate(() => innerWidth >= 1000)

  // Enrollment panel exists in DOM for aria-controls and starts hidden when nodes exist.
  const enrollToggle = page.getByRole('button', { name: '展开接入节点' })
  await expect(enrollToggle).toHaveAttribute('aria-expanded', 'false')
  await expect(enrollToggle).toHaveAttribute('aria-controls', 'admin-node-enroll-panel')
  await expect(page.locator('#admin-node-enroll-panel')).toHaveCount(1)
  await expect(page.getByRole('button', { name: '生成一次性注册令牌' })).toBeHidden()

  const searchInput = page.getByLabel('搜索节点')
  const statusFilter = page.getByRole('combobox', { name: '节点状态', exact: true })
  await statusFilter.click()
  await expect(page.getByRole('option', { name: '全部', exact: true })).toBeVisible()
  await expect(page.getByRole('option', { name: '已隐藏', exact: true })).toBeVisible()
  await expect(page.getByRole('option', { name: '凭据已撤销', exact: true })).toBeVisible()
  await expect(page.getByRole('option', { name: '服务商流量', exact: true })).toBeVisible()
  await page.keyboard.press('Escape')

  // Clearing search must return focus to the search input instead of dropping focus to body.
  await searchInput.fill('cc7788')
  const list = page.getByRole('list', { name: '可管理节点' })
  await expect(list.getByRole('button')).toHaveCount(1)
  await expect(list.getByRole('button', { name: /Gamma US/ })).toBeVisible()
  await page.getByRole('button', { name: '清空', exact: true }).click()
  await expect(searchInput).toHaveValue('')
  await expect(searchInput).toBeFocused()

  if (isDesktop) {
    // Desktop starts in status-first summary mode before entering edit on demand.
    await expect(page.getByRole('heading', { name: 'Alpha SG', exact: true })).toBeVisible()
    await expect(page.getByText('凭据未撤销', { exact: true })).toBeVisible()
    await expect(page.getByRole('button', { name: '保存节点' })).toHaveCount(0)
    await page.getByRole('button', { name: '编辑节点' }).click()

    // Desktop: filtering out the currently edited node must NOT implicitly switch editor or discard dirty input.
    const remarkInput = page.getByLabel('公开备注')
    await expect(remarkInput).toHaveValue('Primary Singapore edge')
    await remarkInput.fill('Dirty SG remark preserved across filter')

    await statusFilter.click()
    await page.getByRole('option', { name: '已隐藏', exact: true }).click()
    await expect(list.getByRole('button', { name: /Beta JP/ })).toBeVisible()
    await expect(list.getByRole('button', { name: /Alpha SG/ })).toHaveCount(0)
    await expect(page.getByRole('heading', { name: 'Alpha SG', exact: true })).toBeVisible()
    await expect(remarkInput).toHaveValue('Dirty SG remark preserved across filter')
    await expect(page.getByRole('status').filter({ hasText: '不在当前筛选结果中' })).toBeVisible()

    await page.getByRole('button', { name: '清除筛选并显示当前节点' }).click()
    await expect(list.getByRole('button', { name: /Alpha SG/ })).toBeVisible()
    await expect(remarkInput).toHaveValue('Dirty SG remark preserved across filter')

    // Trigger refresh failure to check Save + Resync same-row height alignment (>= 44px).
    failNextStateRefresh = true
    await page.getByRole('button', { name: '保存节点' }).click()
    const saveButton = page.getByRole('button', { name: '保存节点' })
    const resyncButton = page.getByRole('button', { name: '重新同步', exact: true })
    await expect(resyncButton).toBeVisible()
    const saveBox = await saveButton.boundingBox()
    const resyncBox = await resyncButton.boundingBox()
    expect(saveBox).not.toBeNull()
    expect(resyncBox).not.toBeNull()
    expect(saveBox!.height).toBeGreaterThanOrEqual(44)
    expect(resyncBox!.height).toBeGreaterThanOrEqual(44)
    expect(Math.abs(saveBox!.height - resyncBox!.height)).toBeLessThanOrEqual(1)
    await resyncButton.click()
    await expect(page.getByRole('status').filter({ hasText: '已重新同步最新状态' })).toBeVisible()

    // Viewing monitor (/instance/:id) and navigating back restores search, filter, and selected non-first node context.
    await statusFilter.click()
    await page.getByRole('option', { name: '服务商流量', exact: true }).click()
    await searchInput.fill('Scroll Node 12')
    await list.getByRole('button', { name: /Scroll Node 12/ }).click()
    await expect(page.getByRole('heading', { name: 'Scroll Node 12', exact: true })).toBeVisible()
    await page.getByRole('button', { name: '查看监控' }).click()
    await expect(page).toHaveURL('/instance/dd000021-0000-0000-0000-000000000000')
    await page.goBack()
    await expect(page).toHaveURL(/section=nodes&node=dd000021-/)
    await expect(searchInput).toHaveValue('Scroll Node 12')
    await expect(statusFilter).toContainText('服务商流量')
    await expect(page.getByRole('heading', { name: 'Scroll Node 12', exact: true })).toBeVisible()
    await page.getByRole('button', { name: '清空', exact: true }).click()
    await list.getByRole('button', { name: /Alpha SG/ }).click()
    await expect(page.getByRole('heading', { name: 'Alpha SG', exact: true })).toBeVisible()
  }
  else {
    // Mobile: starts in list state without editor and without horizontal overflow.
    await expect(page.getByRole('button', { name: '保存节点' })).toHaveCount(0)
    const listOverflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
    expect(listOverflow).toBeLessThanOrEqual(0)

    await statusFilter.click()
    await page.getByRole('option', { name: '服务商流量', exact: true }).click()
    await expect(statusFilter).toContainText('服务商流量')
    await searchInput.fill('Scroll Node')
    await expect(list.getByRole('button')).toHaveCount(14)

    const targetButton = list.getByRole('button', { name: /Scroll Node 12/ })
    await targetButton.scrollIntoViewIfNeeded()
    const scrollBeforeOpen = await page.evaluate(() => Math.round(window.scrollY))
    expect(scrollBeforeOpen).toBeGreaterThan(0)
    const historyLengthBeforeOpen = await page.evaluate(() => window.history.length)

    await targetButton.click()
    await expect(page).toHaveURL(/section=nodes&node=dd000021-/)
    await expect(page.getByRole('heading', { name: 'Scroll Node 12', exact: true })).toBeVisible()
    const advancedToggle = page.getByRole('button', { name: /高级配置/ })
    await expect(advancedToggle).toHaveAttribute('aria-expanded', 'false')
    await expect(page.getByRole('button', { name: '校正本周期本地流量' })).toBeHidden()
    await advancedToggle.click()
    await expect(advancedToggle).toHaveAttribute('aria-expanded', 'true')
    await expect(page.getByRole('button', { name: '校正本周期本地流量' })).toBeVisible()
    const editorOverflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
    expect(editorOverflow).toBeLessThanOrEqual(0)

    // Dirty edit guards returning to list and restores focus to back button on cancel.
    const remarkInput = page.getByLabel('公开备注')
    await remarkInput.fill('Updated mobile remark')
    const backButton = page.getByRole('button', { name: '返回节点列表' })
    await backButton.click()
    const discardDialog = page.getByRole('dialog', { name: '放弃未保存修改？' })
    await expect(discardDialog).toBeVisible()
    await discardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
    await expect(backButton).toBeFocused()

    // Save with refresh failure to verify Save + Resync alignment, then resync and return to list.
    failNextStateRefresh = true
    await page.getByRole('button', { name: '保存节点' }).click()
    const saveButton = page.getByRole('button', { name: '保存节点' })
    const resyncButton = page.getByRole('button', { name: '重新同步', exact: true })
    await expect(resyncButton).toBeVisible()
    const saveBox = await saveButton.boundingBox()
    const resyncBox = await resyncButton.boundingBox()
    expect(saveBox!.height).toBeGreaterThanOrEqual(44)
    expect(resyncBox!.height).toBeGreaterThanOrEqual(44)
    expect(Math.abs(saveBox!.height - resyncBox!.height)).toBeLessThanOrEqual(1)
    await resyncButton.click()
    await expect(page.getByRole('status').filter({ hasText: '已重新同步最新状态' })).toBeVisible()

    // Explicit back uses history.back (no duplicate adjacent list entry), shows brief save feedback, highlights & focuses last node, and restores search/filter/scroll.
    await backButton.click()
    await expect(page).toHaveURL('/admin?section=nodes')
    await expect(searchInput).toHaveValue('Scroll Node')
    await expect(statusFilter).toContainText('服务商流量')
    await expect(page.getByRole('status').filter({ hasText: '已保存节点「Scroll Node 12」' })).toBeVisible()
    const returnedButton = list.getByRole('button', { name: /Scroll Node 12/ })
    await expect(returnedButton).toBeFocused()
    await expect(returnedButton).toHaveAttribute('data-last-active', 'true')
    await expect.poll(() => page.evaluate(() => Math.round(window.scrollY))).toBeGreaterThan(0)
    const scrollAfterReturn = await page.evaluate(() => Math.round(window.scrollY))
    expect(Math.abs(scrollAfterReturn - scrollBeforeOpen)).toBeLessThanOrEqual(80)
    const historyLengthAfterReturn = await page.evaluate(() => window.history.length)
    expect(historyLengthAfterReturn).toBeLessThanOrEqual(historyLengthBeforeOpen + 1)

    // Viewing monitor (/instance/:id) and returning back to mobile editor + list still restores session context.
    await returnedButton.click()
    await page.getByRole('button', { name: '查看监控' }).click()
    await expect(page).toHaveURL('/instance/dd000021-0000-0000-0000-000000000000')
    await page.goBack()
    await expect(page).toHaveURL(/section=nodes&node=dd000021-/)
    await expect(page.getByRole('heading', { name: 'Scroll Node 12', exact: true })).toBeVisible()
    await page.getByRole('button', { name: '返回节点列表' }).click()
    await expect(page).toHaveURL('/admin?section=nodes')
    await expect(searchInput).toHaveValue('Scroll Node')
    await expect(statusFilter).toContainText('服务商流量')
    await expect(list.getByRole('button', { name: /Scroll Node 12/ })).toBeFocused()
    await list.getByRole('button', { name: /Scroll Node 12/ }).click()
  }

  // Danger section starts collapsed and expands to show aligned >=44px controls and concrete confirmation verbs with target node name.
  await page.getByRole('button', { name: /危险操作/ }).click()
  const dangerSection = page.getByRole('region', { name: '危险操作' })
  const dangerButtons = dangerSection.getByRole('button')
  await expect(dangerButtons).toHaveCount(4)
  const boxes = await Promise.all([0, 1, 2, 3].map(index => dangerButtons.nth(index).boundingBox()))
  for (const box of boxes) {
    expect(box).not.toBeNull()
    expect(box!.height).toBeGreaterThanOrEqual(44)
  }
  expect(Math.abs(boxes[0]!.height - boxes[1]!.height)).toBeLessThanOrEqual(1)
  expect(Math.abs(boxes[2]!.height - boxes[3]!.height)).toBeLessThanOrEqual(1)

  await dangerSection.getByRole('button', { name: '重置本周期流量' }).click()
  const resetDialog = page.getByRole('dialog', { name: '重置本周期流量' })
  const expectedTargetName = isDesktop
    ? 'Alpha SG'
    : 'Scroll Node 12'
  await expect(resetDialog).toContainText(expectedTargetName)
  await expect(resetDialog.getByRole('button', { name: '确认重置流量' })).toBeVisible()
  await resetDialog.getByRole('button', { name: '取消' }).click()
  await expect(page.locator('vite-error-overlay')).toHaveCount(0)
})

test('dirty default desktop edit survives viewport narrowing across 1000px and slow GET removal preserves draft without switching target', async ({ page }) => {
  await login(page, '/admin')
  await waitForNode(page.request)
  const initialState = await (await page.request.get('/api/admin/state')).json()
  let nodes = buildSyntheticNodes(initialState.nodes[0])
  let holdNextGet = false
  let failNextGet = false
  let releaseHeldGet: (() => void) | null = null
  let deleteCalls = 0

  await page.route('**/api/admin/state', async (route) => {
    if (holdNextGet) {
      holdNextGet = false
      await new Promise<void>((resolve) => {
        releaseHeldGet = resolve
      })
      // Remove Alpha SG while slow GET is in flight.
      nodes = nodes.filter(item => item.id !== 'aa112233-0000-0000-0000-000000000001')
    }
    if (failNextGet) {
      failNextGet = false
      await route.fulfill({
        status: 503,
        json: { error: 'Synthetic removed-state refresh failure' },
      })
      return
    }
    await route.fulfill({
      json: {
        ...initialState,
        nodes,
      },
    })
  })
  await page.route('**/api/admin/nodes/*/delete', async (route) => {
    deleteCalls++
    await route.fulfill({
      json: { ok: true },
    })
  })

  const originalViewport = page.viewportSize()
  await page.setViewportSize({ width: 1280, height: 800 })
  try {
    await page.goto('/admin?section=nodes')
    await expect(page.getByRole('heading', { name: 'Alpha SG', exact: true })).toBeVisible()
    await page.getByRole('button', { name: '编辑节点' }).click()
    const remarkInput = page.getByLabel('公开备注')
    await remarkInput.fill('Dirty before viewport resize')

    // Narrowing viewport across 1000px must keep Alpha SG selected and preserve dirty draft under guard.
    await page.setViewportSize({ width: 412, height: 915 })
    await expect(page.getByRole('heading', { name: 'Alpha SG', exact: true })).toBeVisible()
    await expect(remarkInput).toHaveValue('Dirty before viewport resize')
    const backButton = page.getByRole('button', { name: '返回节点列表' })
    await backButton.click()
    const discardDialog = page.getByRole('dialog', { name: '放弃未保存修改？' })
    await expect(discardDialog).toBeVisible()
    await discardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
    await expect(remarkInput).toHaveValue('Dirty before viewport resize')

    // Restore desktop viewport and discard draft so we can start a slow top refresh cleanly.
    await page.setViewportSize({ width: 1280, height: 800 })
    await page.getByRole('button', { name: '刷新', exact: true }).click()
    await discardDialog.getByRole('button', { name: '放弃修改并刷新' }).click()
    await expect(remarkInput).toHaveValue('Primary Singapore edge')

    // Start a slow top GET while clean, edit Alpha SG (including billing, quota, unadded tag, and remark) and open Delete dialog while GET is pending, then let GET remove Alpha SG:
    // 1) Delete dialog stays bound to Alpha SG, shows invalidation alert, disables confirm, and never targets Beta JP.
    // 2) Editor enters explicit removed state for Alpha SG (does NOT silently switch to Beta JP), disables saving, and keeps a complete read-only copyable draft snapshot.
    holdNextGet = true
    await page.getByRole('button', { name: '刷新', exact: true }).click()
    await expect.poll(() => releaseHeldGet !== null).toBe(true)

    await remarkInput.fill('Concurrent edit preserved after Alpha removal')
    await page.getByLabel('每周期价格').fill('88.5')
    await page.getByLabel('每周期额度（GiB；0 为不限）').fill('512')
    await page.getByLabel('标签文字').fill('PendingTag10G')
    await page.getByRole('button', { name: /危险操作/ }).click()
    await page.getByRole('button', { name: '删除节点' }).click()
    const deleteDialog = page.getByRole('dialog', { name: '删除节点' })
    await expect(deleteDialog).toContainText('Alpha SG')

    releaseHeldGet?.()
    releaseHeldGet = null
    await expect(deleteDialog.getByRole('alert')).toContainText('节点「Alpha SG」已不存在')
    await expect(deleteDialog.getByRole('button', { name: '确认删除节点' })).toBeDisabled()
    expect(deleteCalls).toBe(0)
    await deleteDialog.getByRole('button', { name: '取消' }).click()
    await expect(deleteDialog).toBeHidden()

    await expect(page.getByRole('heading', { name: 'Beta JP', exact: true })).toHaveCount(0)
    await expect(page.getByRole('alert').filter({ hasText: '节点「Alpha SG」' })).toBeVisible()
    await expect(page.getByRole('button', { name: '保存节点' })).toHaveCount(0)
    const backupSnapshot = page.getByLabel('未保存的节点草稿快照（只读，可复制）')
    await expect(backupSnapshot).toHaveAttribute('readonly', '')
    await expect(backupSnapshot).toHaveValue(/Concurrent edit preserved after Alpha removal/)
    await expect(backupSnapshot).toHaveValue(/88\.5/)
    await expect(backupSnapshot).toHaveValue(/512/)
    await expect(backupSnapshot).toHaveValue(/PendingTag10G/)

    // Top "discard & refresh" in removed state: failed refresh keeps backup; succeeded refresh discards backup while keeping removed context so switching no longer re-prompts.
    failNextGet = true
    await page.getByRole('button', { name: '刷新', exact: true }).click()
    await expect(discardDialog).toBeVisible()
    await discardDialog.getByRole('button', { name: '放弃修改并刷新' }).click()
    await expect(page.getByRole('alert').filter({ hasText: 'Synthetic removed-state refresh failure' })).toBeVisible()
    await expect(backupSnapshot).toBeVisible()

    await page.getByRole('button', { name: '刷新', exact: true }).click()
    await expect(discardDialog).toBeVisible()
    await discardDialog.getByRole('button', { name: '放弃修改并刷新' }).click()
    await expect(backupSnapshot).toHaveCount(0)
    await expect(page.getByRole('heading', { name: 'Beta JP', exact: true })).toHaveCount(0)
    await expect(page.getByRole('alert')).toContainText('节点「Alpha SG」')

    // Now that dirty removed draft was explicitly discarded on refresh, clicking Beta JP switches cleanly without another discard dialog.
    await page.getByRole('list', { name: '可管理节点' }).getByRole('button', { name: /Beta JP/ }).click()
    await expect(discardDialog).toHaveCount(0)
    await expect(page.getByRole('heading', { name: 'Beta JP', exact: true })).toBeVisible()
    await expect(page.getByText('Hidden Tokyo staging')).toBeVisible()
  }
  finally {
    if (originalViewport)
      await page.setViewportSize(originalViewport)
  }
})

test('explicit invalid node deep link shows not-found, revoked node disables rotate/revoke, and deleting first node with refresh failure hides it immediately', async ({ page }) => {
  await login(page, '/admin')
  await waitForNode(page.request)
  const initialState = await (await page.request.get('/api/admin/state')).json()
  let nodes = buildSyntheticNodes(initialState.nodes[0])
  let failRefreshAfterDelete = false
  let deleteCalls = 0

  await page.route('**/api/admin/state', async (route) => {
    if (failRefreshAfterDelete) {
      await route.fulfill({
        status: 503,
        json: { error: 'Post-delete state refresh failed' },
      })
      return
    }
    await route.fulfill({
      json: {
        ...initialState,
        nodes,
      },
    })
  })
  await page.route('**/api/admin/nodes/*/delete', async (route) => {
    deleteCalls++
    nodes = nodes.filter(item => item.id !== 'aa112233-0000-0000-0000-000000000001')
    failRefreshAfterDelete = true
    await route.fulfill({
      json: { ok: true },
    })
  })

  const isDesktop = await page.evaluate(() => innerWidth >= 1000)

  // Revoked node disables rotate & revoke, scopes guidance to danger region, and offers direct enroll access on mobile.
  await page.goto('/admin?section=nodes&node=cc778899-0000-0000-0000-000000000003')
  await expect(page.getByRole('heading', { name: 'Gamma US', exact: true })).toBeVisible()
  await expect(page.locator('#node-revoked-readonly-notice')).toContainText('配置为只读')
  await expect(page.getByRole('button', { name: '查看监控' })).toBeEnabled()
  if (isDesktop) {
    await expect(page.getByRole('button', { name: '编辑节点' })).toBeDisabled()
  }
  else {
    await expect(page.getByLabel('名称', { exact: true })).toBeDisabled()
    await expect(page.getByRole('button', { name: '保存节点' })).toBeDisabled()
    await page.getByRole('button', { name: '查看标签详情' }).click()
    await expect(page.locator('#node-tags')).toBeDisabled()
  }
  await page.getByRole('button', { name: /危险操作/ }).click()
  const dangerRegion = page.getByRole('region', { name: '危险操作' })
  await expect(dangerRegion.getByRole('button', { name: '轮换 Agent 凭据' })).toBeDisabled()
  await expect(dangerRegion.getByRole('button', { name: '撤销 Agent 凭据' })).toBeDisabled()
  await expect(dangerRegion.getByRole('button', { name: '删除节点' })).toBeEnabled()
  await expect(dangerRegion.getByText('独立新节点')).toBeVisible()
  if (!isDesktop) {
    await dangerRegion.getByRole('button', { name: '打开接入节点面板' }).click()
    await expect(page.getByRole('button', { name: '生成一次性注册令牌' })).toBeVisible()
    await page.getByRole('button', { name: '收起接入节点' }).click()
  }

  // Confirmed delete of the FIRST node (Alpha SG) with post-delete GET 503 immediately hides Alpha SG from list & editor while refresh is still failed, exposes read-only resync, and never replays DELETE.
  await page.goto('/admin?section=nodes')
  if (!isDesktop)
    await page.getByRole('list', { name: '可管理节点' }).getByRole('button', { name: /Alpha SG/ }).click()
  await expect(page.getByRole('heading', { name: 'Alpha SG', exact: true })).toBeVisible()
  await page.getByRole('button', { name: /危险操作/ }).click()
  await page.getByRole('button', { name: '删除节点' }).click()
  const deleteDialog = page.getByRole('dialog', { name: '删除节点' })
  await deleteDialog.getByRole('button', { name: '确认删除节点' }).click()
  await expect(deleteDialog).toBeHidden()
  await expect(page).toHaveURL('/admin?section=nodes')
  await expect(page.getByText('未找到该节点')).toHaveCount(0)
  await expect(page.getByRole('alert')).toContainText('Post-delete state refresh failed')

  const list = page.getByRole('list', { name: '可管理节点' })
  await expect(list).toBeVisible()
  await expect(list.getByRole('button', { name: /Alpha SG/ })).toHaveCount(0)
  await expect(list.getByRole('button', { name: /Beta JP/ })).toBeVisible()
  if (isDesktop)
    await expect(page.getByRole('heading', { name: 'Beta JP', exact: true })).toBeVisible()
  else
    await expect(page.getByRole('button', { name: '保存节点' })).toHaveCount(0)

  failRefreshAfterDelete = false
  await page.getByRole('button', { name: '重新同步', exact: true }).click()
  await expect(page.getByRole('status').filter({ hasText: '已重新同步最新状态' })).toBeVisible()
  await expect(list.getByRole('button', { name: /Alpha SG/ })).toHaveCount(0)
  expect(deleteCalls).toBe(1)

  // Explicit invalid deep link MUST show not-found and MUST NOT render an editable form for Alpha SG.
  await page.goto('/admin?section=nodes&node=nonexistent-node-404')
  await expect(page.getByRole('alert')).toContainText('nonexistent-node-404')
  await expect(page.getByRole('button', { name: '保存节点' })).toHaveCount(0)
  await expect(page.getByLabel('公开备注')).toHaveCount(0)

  await page.getByRole('button', { name: '返回节点列表' }).click()
  await expect(page).toHaveURL('/admin?section=nodes')
  await expect(page.getByRole('list', { name: '可管理节点' })).toBeVisible()

  // Zero-node state auto-expands enrollment panel so onboarding is immediately actionable.
  nodes = []
  await page.goto('/admin?section=nodes')
  await expect(page.getByRole('button', { name: '收起接入节点' })).toHaveAttribute('aria-expanded', 'true')
  await expect(page.getByRole('button', { name: '生成一次性注册令牌' })).toBeVisible()
  await expect(page.locator('vite-error-overlay')).toHaveCount(0)
})

test('revocation during a node refresh keeps the draft but prevents saving', async ({ page }) => {
  await login(page, '/admin')
  await waitForNode(page.request)
  const state = await (await page.request.get('/api/admin/state')).json()
  const [node] = buildSyntheticNodes(state.nodes[0])
  let saveRequests = 0
  let revokeOnRefresh = false
  const refreshGate: { release?: () => void } = {}

  await page.route('**/api/admin/state', async (route) => {
    if (revokeOnRefresh && !refreshGate.release) {
      await new Promise<void>((resolve) => {
        refreshGate.release = resolve
      })
    }
    const currentNode = { ...node, disabled: revokeOnRefresh }
    await route.fulfill({
      json: {
        ...state,
        nodes: [currentNode],
      },
    })
  })
  await page.route(/\/api\/admin\/nodes\/[^/]+$/, async (route) => {
    saveRequests++
    await route.fulfill({ status: 404 })
  })

  await page.goto(`/admin?section=nodes&node=${node.id}`)
  if (await page.evaluate(() => innerWidth >= 1000))
    await page.getByRole('button', { name: '编辑节点' }).click()
  const remark = page.getByLabel('公开备注')
  await expect(remark).toBeEnabled()

  revokeOnRefresh = true
  await page.getByRole('button', { name: '刷新', exact: true }).click()
  await expect.poll(() => Boolean(refreshGate.release)).toBe(true)
  await remark.fill('Draft preserved after revocation')
  refreshGate.release?.()

  await expect(page.locator('#node-revoked-readonly-notice')).toContainText('草稿已保留')
  await expect(remark).toHaveValue('Draft preserved after revocation')
  await expect(remark).toBeDisabled()
  await expect(page.getByRole('button', { name: '保存节点' })).toBeDisabled()
  await page.locator('#node-edit-form').evaluate((form) => {
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  })
  await expect(page.getByRole('alert').filter({ hasText: '已阻止本次保存' })).toBeVisible()
  expect(saveRequests).toBe(0)
})

test('401 session expiry while saving a dirty node exits cleanly to login without a discard prompt', async ({ page }) => {
  await login(page, '/admin')
  await waitForNode(page.request)
  const initialState = await (await page.request.get('/api/admin/state')).json()
  const nodes = buildSyntheticNodes(initialState.nodes[0])
  let expired = false

  await page.route('**/api/admin/state', route => route.fulfill({
    json: {
      ...initialState,
      nodes,
    },
  }))
  await page.route('**/api/admin/nodes/*', async (route) => {
    expired = true
    await route.fulfill({
      status: 401,
      json: { error: 'Session expired' },
    })
  })
  await page.route('**/api/auth/status', route => route.fulfill({
    json: {
      initialized: true,
      logged_in: !expired,
      username: expired
        ? null
        : 'admin',
      csrf_token: 'synthetic-csrf',
      totp_enabled: false,
      oauth_enabled: false,
      oauth_totp_required: false,
    },
  }))

  await page.goto('/admin?section=nodes&node=aa112233-0000-0000-0000-000000000001')
  if (await page.evaluate(() => innerWidth >= 1000))
    await page.getByRole('button', { name: '编辑节点' }).click()
  await page.getByLabel('公开备注').fill('Dirty before 401 expiry')
  await page.getByRole('button', { name: '保存节点' }).click()
  await expect(page).toHaveURL(/\/login\?redirect=/)
  await expect(page.getByRole('dialog', { name: '放弃未保存修改？' })).toBeHidden()
  await expect(page.locator('vite-error-overlay')).toHaveCount(0)
})

function buildThirtyNodeFleet(baseNode: Record<string, unknown>) {
  return [
    ...Array.from({ length: 6 }, (_, index) => ({
      ...baseNode,
      id: `300000${String(index + 1).padStart(2, '0')}-0000-0000-0000-000000000000`,
      name: index === 0
        ? 'Fleet SG 1 Very Long Edge Name For Narrow Truncation Check'
        : `Fleet SG ${index + 1}`,
      region: index === 1
        ? 'sg'
        : index === 2
          ? '🇸🇬'
          : 'SG',
      group: 'Asia',
      hidden: index === 0,
      disabled: false,
      traffic_source: index >= 4
        ? 'provider'
        : 'local',
      public_remark: `Synthetic SG node ${index + 1}`,
    })),
    ...Array.from({ length: 5 }, (_, index) => ({
      ...baseNode,
      id: `300000${String(index + 7).padStart(2, '0')}-0000-0000-0000-000000000000`,
      name: `Fleet JP ${index + 1}`,
      region: 'JP',
      group: 'Asia',
      hidden: index === 0,
      disabled: false,
      traffic_source: index === 0
        ? 'provider'
        : 'local',
      public_remark: `Synthetic JP node ${index + 1}`,
    })),
    ...Array.from({ length: 5 }, (_, index) => ({
      ...baseNode,
      id: `300000${String(index + 12).padStart(2, '0')}-0000-0000-0000-000000000000`,
      name: `Fleet HK ${index + 1}`,
      region: index === 0
        ? '🇭🇰'
        : 'HK',
      group: 'Asia',
      hidden: false,
      disabled: false,
      traffic_source: 'local',
      public_remark: `Synthetic HK node ${index + 1}`,
    })),
    ...Array.from({ length: 5 }, (_, index) => ({
      ...baseNode,
      id: `300000${String(index + 17).padStart(2, '0')}-0000-0000-0000-000000000000`,
      name: `Fleet US ${index + 1}`,
      region: 'US',
      group: 'Americas',
      hidden: false,
      disabled: index === 0,
      traffic_source: index === 0
        ? 'provider'
        : 'local',
      public_remark: `Synthetic US node ${index + 1}`,
    })),
    ...Array.from({ length: 4 }, (_, index) => ({
      ...baseNode,
      id: `300000${String(index + 22).padStart(2, '0')}-0000-0000-0000-000000000000`,
      name: `Fleet DE ${index + 1}`,
      region: 'DE',
      group: 'Europe',
      hidden: false,
      disabled: false,
      traffic_source: 'local',
      public_remark: `Synthetic DE node ${index + 1}`,
    })),
    ...Array.from({ length: 3 }, (_, index) => ({
      ...baseNode,
      id: `300000${String(index + 26).padStart(2, '0')}-0000-0000-0000-000000000000`,
      name: `Fleet EU ${index + 1}`,
      region: index === 1
        ? 'eu'
        : index === 2
          ? '🇪🇺'
          : 'EU',
      group: 'Europe',
      hidden: false,
      disabled: false,
      traffic_source: 'local',
      public_remark: `Synthetic EU node ${index + 1}`,
    })),
    {
      ...baseNode,
      id: '30000029-0000-0000-0000-000000000000',
      name: 'Fleet Unassigned 1',
      region: '',
      group: 'Misc',
      hidden: true,
      disabled: false,
      traffic_source: 'local',
      public_remark: 'Synthetic unassigned node 1',
    },
    {
      ...baseNode,
      id: '30000030-0000-0000-0000-000000000000',
      name: 'Fleet Unassigned 2',
      region: '   ',
      group: 'Misc',
      hidden: false,
      disabled: false,
      traffic_source: 'local',
      public_remark: 'Synthetic unassigned node 2',
    },
  ]
}

test('30-node fleet supports combined region filtering, compact 375px rows, keyboard navigation, draft/pending sync badges, and deep link regression', async ({ page }) => {
  await login(page, '/admin')
  await waitForNode(page.request)
  const initialState = await (await page.request.get('/api/admin/state')).json()
  const nodes = buildThirtyNodeFleet(initialState.nodes[0])
  expect(nodes).toHaveLength(30)
  let failNextStateRefresh = false

  await page.route('**/api/admin/state', async (route) => {
    if (failNextStateRefresh) {
      failNextStateRefresh = false
      await route.fulfill({
        status: 503,
        json: { error: 'Synthetic 30-node save refresh failure' },
      })
      return
    }
    await route.fulfill({
      json: {
        ...initialState,
        nodes,
      },
    })
  })
  await page.route('**/api/admin/nodes/*', async (route) => {
    const body = route.request().postDataJSON()
    const idx = nodes.findIndex(item => item.id === body.id)
    if (idx >= 0) {
      nodes[idx] = {
        ...nodes[idx],
        ...body,
      }
    }
    await route.fulfill({
      json: { ok: true },
    })
  })

  const originalViewport = page.viewportSize()
  const isDesktopProject = (originalViewport?.width ?? 1280) >= 1000
  const targetViewport = isDesktopProject
    ? { width: 1280, height: 800 }
    : { width: 375, height: 812 }

  async function expectZeroOverflow(): Promise<void> {
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
    expect(overflow).toBeLessThanOrEqual(0)
  }

  try {
    await page.setViewportSize(targetViewport)
    await page.goto('/admin?section=nodes')
    await expectZeroOverflow()

    const list = page.getByRole('list', { name: '可管理节点' })
    const searchInput = page.getByLabel('搜索节点')
    const regionFilter = page.getByRole('combobox', { name: '地区', exact: true })
    const statusFilter = page.getByRole('combobox', { name: '节点状态', exact: true })

    await expect(page.getByRole('status').filter({ hasText: '共 30 台' })).toBeVisible()
    await expect(list.getByRole('button')).toHaveCount(30)

    // Compact row content: normal active row keeps name + normalized region badge and omits short ID & traffic source.
    const sg1Row = list.getByRole('button', { name: /Fleet SG 1/ })
    const sg2Row = list.getByRole('button', { name: /Fleet SG 2/ })
    const us1Row = list.getByRole('button', { name: /Fleet US 1/ })
    const unassigned1Row = list.getByRole('button', { name: /Fleet Unassigned 1/ })
    await expect(sg2Row.getByText('SG', { exact: true })).toBeVisible()
    await expect(sg2Row).not.toContainText('30000002')
    await expect(sg2Row).not.toContainText('本地流量')
    await expect(sg2Row).not.toContainText('服务商流量')
    const sg2Box = await sg2Row.boundingBox()
    expect(sg2Box).not.toBeNull()
    expect(sg2Box!.height).toBeGreaterThanOrEqual(44)
    expect(sg2Box!.height).toBeLessThanOrEqual(56)

    // Status badges stay visible alongside normalized region badges (hidden, revoked, unassigned).
    await expect(sg1Row.getByText('SG', { exact: true })).toBeVisible()
    await expect(sg1Row.getByText('已隐藏', { exact: true })).toBeVisible()
    await expect(us1Row.getByText('US', { exact: true })).toBeVisible()
    await expect(us1Row.getByText('凭据已撤销', { exact: true })).toBeVisible()
    await expect(unassigned1Row.getByText('无地区', { exact: true })).toBeVisible()
    await expect(unassigned1Row.getByText('已隐藏', { exact: true })).toBeVisible()

    // Filter controls keep >= 44px height and align cleanly at 375px without overflow.
    const searchBox = await searchInput.boundingBox()
    const regionBox = await regionFilter.boundingBox()
    const statusBox = await statusFilter.boundingBox()
    expect(searchBox!.height).toBeGreaterThanOrEqual(44)
    expect(regionBox!.height).toBeGreaterThanOrEqual(44)
    expect(statusBox!.height).toBeGreaterThanOrEqual(44)
    if (!isDesktopProject)
      expect(Math.abs(regionBox!.height - statusBox!.height)).toBeLessThanOrEqual(1)

    // Region options normalize codes/flag emojis, include unassigned bucket, and combine with status + search.
    await regionFilter.click()
    await expect(page.getByRole('option', { name: '全部地区', exact: true })).toBeVisible()
    await expect(page.getByRole('option', { name: 'DE · 德国（4）', exact: true })).toBeVisible()
    await expect(page.getByRole('option', { name: 'EU · 欧盟（3）', exact: true })).toBeVisible()
    await expect(page.getByRole('option', { name: 'HK · 香港（5）', exact: true })).toBeVisible()
    await expect(page.getByRole('option', { name: 'JP · 日本（5）', exact: true })).toBeVisible()
    await expect(page.getByRole('option', { name: 'SG · 新加坡（6）', exact: true })).toBeVisible()
    await expect(page.getByRole('option', { name: 'US · 美国（5）', exact: true })).toBeVisible()
    await expect(page.getByRole('option', { name: '无地区（2）', exact: true })).toBeVisible()
    await page.getByRole('option', { name: 'SG · 新加坡（6）', exact: true }).click()

    await expect(page.getByRole('status').filter({ hasText: '显示 6 / 30 台' })).toBeVisible()
    await expect(list.getByRole('button')).toHaveCount(6)
    await expectZeroOverflow()
    if (!isDesktopProject) {
      const selectedRegionBox = await regionFilter.boundingBox()
      const currentStatusBox = await statusFilter.boundingBox()
      expect(Math.abs(selectedRegionBox!.height - currentStatusBox!.height)).toBeLessThanOrEqual(1)
    }

    await statusFilter.click()
    await page.getByRole('option', { name: '服务商流量', exact: true }).click()
    await expect(page.getByRole('status').filter({ hasText: '显示 2 / 30 台' })).toBeVisible()
    await expect(list.getByRole('button')).toHaveCount(2)
    await expect(list.getByRole('button', { name: /Fleet SG 5/ })).toBeVisible()
    await expect(list.getByRole('button', { name: /Fleet SG 6/ })).toBeVisible()

    // Faceted region counts update for active status filter; empty intersection explains active criteria and resets cleanly.
    await regionFilter.click()
    await expect(page.getByRole('option', { name: 'SG · 新加坡（2）', exact: true })).toBeVisible()
    await expect(page.getByRole('option', { name: 'DE · 德国（0）', exact: true })).toBeVisible()
    await page.getByRole('option', { name: 'DE · 德国（0）', exact: true }).click()
    await expect(page.getByRole('status').filter({ hasText: '显示 0 / 30 台' })).toBeVisible()
    await expect(page.getByText('没有符合当前搜索或筛选条件的节点。')).toBeVisible()
    await expect(page.getByText('当前条件：地区：DE · 德国 · 状态：服务商流量')).toBeVisible()

    await searchInput.fill('relay')
    await expect(page.getByText('当前条件：地区：DE · 德国 · 状态：服务商流量 · 搜索：“relay”')).toBeVisible()
    await searchInput.press('Escape')
    await expect(searchInput).toHaveValue('')
    await expect(page.getByText('当前条件：地区：DE · 德国 · 状态：服务商流量')).toBeVisible()

    await page.getByRole('button', { name: '重置筛选', exact: true }).click()
    await expect(searchInput).toBeFocused()
    await expect(page.getByRole('status').filter({ hasText: '共 30 台' })).toBeVisible()
    await expect(regionFilter).toContainText('全部地区')
    await expect(statusFilter).toContainText('全部')
    await expect(list.getByRole('button')).toHaveCount(30)

    // Unassigned region filter isolates empty/whitespace region nodes.
    await regionFilter.click()
    await page.getByRole('option', { name: '无地区（2）', exact: true }).click()
    await expect(page.getByRole('status').filter({ hasText: '显示 2 / 30 台' })).toBeVisible()
    await expect(list.getByRole('button', { name: /Fleet Unassigned 1/ })).toBeVisible()
    await expect(list.getByRole('button', { name: /Fleet Unassigned 2/ })).toBeVisible()
    await page.getByRole('button', { name: '清空', exact: true }).click()
    await expect(searchInput).toBeFocused()
    await expect(list.getByRole('button')).toHaveCount(30)

    // Keyboard navigation (ArrowDown / End / Home) moves focus across list items without silently switching selection.
    await sg1Row.focus()
    await page.keyboard.press('ArrowDown')
    await expect(sg2Row).toBeFocused()
    await page.keyboard.press('End')
    await expect(list.getByRole('button', { name: /Fleet Unassigned 2/ })).toBeFocused()
    await page.keyboard.press('Home')
    await expect(sg1Row).toBeFocused()

    if (isDesktopProject) {
      // Desktop keeps independent scroll container for 30 nodes.
      const hasIndependentScroll = await list.evaluate(el => el.scrollHeight > el.clientHeight)
      expect(hasIndependentScroll).toBe(true)

      // Unsaved draft badge + region filter does not discard or switch currently edited node.
      await expect(page.getByRole('heading', { name: 'Fleet SG 1 Very Long Edge Name For Narrow Truncation Check', exact: true })).toBeVisible()
      await page.getByRole('button', { name: '编辑节点' }).click()
      const remarkInput = page.getByLabel('公开备注')
      await remarkInput.fill('Dirty 30-node SG remark')
      await expect(sg1Row.getByText('未保存', { exact: true })).toBeVisible()

      await regionFilter.click()
      await page.getByRole('option', { name: 'JP · 日本（5）', exact: true }).click()
      await expect(sg1Row).toHaveCount(0)
      await expect(remarkInput).toHaveValue('Dirty 30-node SG remark')
      await expect(page.getByRole('status').filter({ hasText: '不在当前筛选结果中' })).toBeVisible()
      await page.getByRole('button', { name: '清除筛选并显示当前节点' }).click()
      await expect(sg1Row).toBeVisible()
      await expect(remarkInput).toHaveValue('Dirty 30-node SG remark')

      // Pending sync badge appears on POST 200 + GET 503 and clears after resync.
      failNextStateRefresh = true
      await page.getByRole('button', { name: '保存节点' }).click()
      await expect(sg1Row.getByText('待同步', { exact: true })).toBeVisible()
      await page.getByRole('button', { name: '重新同步', exact: true }).click()
      await expect(page.getByRole('status').filter({ hasText: '已重新同步最新状态' })).toBeVisible()
      await expect(sg1Row.getByText('待同步', { exact: true })).toHaveCount(0)

      // Deep link to 28th node loads summary (with short ID & traffic source) and scrolls the node into view inside the list.
      await page.goto('/admin?section=nodes&node=30000028-0000-0000-0000-000000000000')
      await expect(page.getByRole('heading', { name: 'Fleet EU 3', exact: true })).toBeVisible()
      await expect(page.getByText('30000028', { exact: true })).toBeVisible()
      await expect(page.getByText('本地网卡周期流量', { exact: true })).toBeVisible()
      const eu3Row = list.getByRole('button', { name: /Fleet EU 3/ })
      await expect(eu3Row).toHaveAttribute('aria-current', 'true')
      await expect.poll(async () => {
        const listBounds = await list.boundingBox()
        const rowBounds = await eu3Row.boundingBox()
        if (!listBounds || !rowBounds)
          return false
        return rowBounds.y >= listBounds.y - 1 && rowBounds.y + rowBounds.height <= listBounds.y + listBounds.height + 1
      }).toBe(true)
      await expectZeroOverflow()
    }
    else {
      // Mobile 375px: long list provides a >= 44px back-to-top filter jump that scrolls below sticky header and focuses search.
      const backToTopButton = page.getByRole('button', { name: '返回顶部筛选', exact: true })
      await backToTopButton.scrollIntoViewIfNeeded()
      const backToTopBox = await backToTopButton.boundingBox()
      expect(backToTopBox!.height).toBeGreaterThanOrEqual(44)
      const scrollBeforeTopJump = await page.evaluate(() => Math.round(window.scrollY))
      expect(scrollBeforeTopJump).toBeGreaterThan(200)
      await backToTopButton.click()
      await expect(searchInput).toBeFocused()
      await expect.poll(() => page.evaluate(() => Math.round(window.scrollY))).toBeLessThan(scrollBeforeTopJump)
      await expect.poll(async () => {
        const box = await searchInput.boundingBox()
        return box !== null && box.y >= 56 && box.y <= 240
      }).toBe(true)

      // Scroll down to 24th node -> edit -> unsaved guard -> POST 200 + GET 503 -> return restores scroll/focus with 待同步 & 上次查看 badges.
      const de3Row = list.getByRole('button', { name: /Fleet DE 3/ })
      await de3Row.scrollIntoViewIfNeeded()
      const scrollBeforeOpen = await page.evaluate(() => Math.round(window.scrollY))
      expect(scrollBeforeOpen).toBeGreaterThan(0)
      await de3Row.click()
      await expect(page).toHaveURL(/section=nodes&node=30000024-/)
      await expect(page.getByRole('heading', { name: 'Fleet DE 3', exact: true })).toBeVisible()
      await expect(page.getByText('30000024', { exact: true })).toBeVisible()
      await expectZeroOverflow()

      const remarkInput = page.getByLabel('公开备注')
      await remarkInput.fill('Mobile 375px dirty remark')
      const backButton = page.getByRole('button', { name: '返回节点列表' })
      await backButton.click()
      const discardDialog = page.getByRole('dialog', { name: '放弃未保存修改？' })
      await expect(discardDialog).toBeVisible()
      await discardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
      await expect(backButton).toBeFocused()

      // Native browser Back while dirty also guards edits without corrupting later list scroll restoration.
      await page.evaluate(() => history.back())
      await expect(discardDialog).toBeVisible()
      await discardDialog.getByRole('button', { name: '取消，继续编辑' }).click()
      await expect(page).toHaveURL(/section=nodes&node=30000024-/)

      failNextStateRefresh = true
      await page.getByRole('button', { name: '保存节点' }).click()
      await expect(page.getByRole('button', { name: '重新同步', exact: true })).toBeVisible()
      await backButton.click()
      await expect(page).toHaveURL('/admin?section=nodes')
      const returnedDe3 = list.getByRole('button', { name: /Fleet DE 3/ })
      await expect(returnedDe3).toBeFocused()
      await expect(returnedDe3).toHaveAttribute('data-last-active', 'true')
      await expect(returnedDe3.getByText('待同步', { exact: true })).toBeVisible()
      await expect(returnedDe3.getByText('上次查看', { exact: true })).toBeVisible()
      await expect.poll(async () => Math.abs((await page.evaluate(() => Math.round(window.scrollY))) - scrollBeforeOpen)).toBeLessThanOrEqual(80)
      await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
      const scrollAfterReturn = await page.evaluate(() => Math.round(window.scrollY))
      expect(Math.abs(scrollAfterReturn - scrollBeforeOpen)).toBeLessThanOrEqual(80)

      await returnedDe3.click()
      await page.getByRole('button', { name: '重新同步', exact: true }).click()
      await expect(page.getByRole('status').filter({ hasText: '已重新同步最新状态' })).toBeVisible()
      await page.getByRole('button', { name: '返回节点列表' }).click()
      await expect(page).toHaveURL('/admin?section=nodes')
      await expect(returnedDe3).toBeVisible()
      await expect(returnedDe3.getByText('待同步', { exact: true })).toHaveCount(0)

      // Region filter persists across opening a node and returning to mobile list.
      await regionFilter.click()
      await page.getByRole('option', { name: 'SG · 新加坡（6）', exact: true }).click()
      await list.getByRole('button', { name: /Fleet SG 2/ }).click()
      await expect(page.getByRole('heading', { name: 'Fleet SG 2', exact: true })).toBeVisible()
      await page.getByRole('button', { name: '返回节点列表' }).click()
      await expect(page).toHaveURL('/admin?section=nodes')
      await expect(regionFilter).toContainText('SG · 新加坡')
      await expect(list.getByRole('button', { name: /Fleet SG 2/ })).toBeFocused()

      // Deep link to 28th node opens directly on 375px and returns focus to that node in list.
      await page.goto('/admin?section=nodes&node=30000028-0000-0000-0000-000000000000')
      await expect(page.getByRole('heading', { name: 'Fleet EU 3', exact: true })).toBeVisible()
      await expectZeroOverflow()
      await page.getByRole('button', { name: '返回节点列表' }).click()
      await expect(page).toHaveURL('/admin?section=nodes')
      await expect(list.getByRole('button', { name: /Fleet EU 3/ })).toBeFocused()
      await expectZeroOverflow()
    }

    await expect(page.locator('vite-error-overlay')).toHaveCount(0)
  }
  finally {
    if (originalViewport)
      await page.setViewportSize(originalViewport)
  }
})
