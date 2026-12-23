import { expect, test, type Page } from '@playwright/test'
import { callApi, openSettings } from './helpers'

const card = (page: Page, version: string) => page.locator('.settings-update-card', { hasText: version })

test('读不到版本列表时不说已是最新', async ({ page }) => {
  await page.route('**/api/update/check*', async route => {
    const response = await route.fetch()
    await route.fulfill({ response, json: { ...await response.json(), has_update: false, versions: [] } })
  })
  await page.goto('/')
  await openSettings(page, '数据与更新')
  await expect(page.getByText('检查更新失败：没有读到版本列表')).toBeVisible()
  await expect(page.getByText('已是最新版本')).toHaveCount(0)
})

// 两个发布来自 releaseRecordings.mjs，只有 serve-rust.sh 会回放。
test.describe('更新', { tag: '@replay' }, () => {
  test('列出新版本；日志能打开，读不到时说明', async ({ page }) => {
    await page.goto('/')
    await openSettings(page, '数据与更新')
    await expect(page.getByText('发现新版本 9.9.10')).toBeVisible()
    await expect(card(page, '9.9.10')).toContainText('需要完整镜像更新')
    await expect(card(page, '9.9.10')).toContainText('此版本没有应用包产物，请使用完整镜像更新。')
    await expect(card(page, '9.9.9').getByRole('button', { name: '下载并更新' })).toBeEnabled()

    const changelog = page.getByRole('dialog', { name: '更新日志' })
    await card(page, '9.9.10').getByRole('button', { name: '更新日志' }).click()
    await expect(changelog.getByRole('heading', { name: '新功能' })).toBeVisible()
    await expect(changelog.getByRole('listitem')).toHaveText('需要换镜像的版本')
    await changelog.getByRole('button', { name: '关闭更新日志' }).click()

    await card(page, '9.9.9').getByRole('button', { name: '更新日志' }).click()
    await expect(changelog.getByText('没有读到这个版本的更新日志')).toBeVisible()
    await changelog.getByRole('button', { name: '关闭更新日志' }).click()
  })

  test('应用包校验不通过：说明原因，版本不变，可以重试', async ({ page }) => {
    page.on('dialog', dialog => dialog.accept())
    await page.goto('/')
    const { version } = await callApi<{ version: string }>(page, '/version')
    await openSettings(page, '数据与更新')
    const update = card(page, '9.9.9').getByRole('button', { name: '下载并更新' })
    await update.click()
    await expect(page.getByText('更新失败: 应用包 sha256 校验失败。')).toBeVisible({ timeout: 20_000 })
    await expect(update).toBeEnabled()
    expect((await callApi<{ version: string }>(page, '/version')).version).toBe(version)
  })
})
