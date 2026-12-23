import fs from 'node:fs'
import path from 'node:path'
import { expect, test, type Page } from '@playwright/test'
import { callApi, findMovie, openSettings } from './helpers'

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
    await expect(page.getByText('更新失败: 应用包 sha256 校验失败。')).toBeVisible({ timeout: 60_000 })
    await expect(update).toBeEnabled()
    expect((await callApi<{ version: string }>(page, '/version')).version).toBe(version)
  })

  /** 切换后服务会重启，页面自动刷新。 */
  const switchTo = async (page: Page, button: string, version: string) => {
    // 刷新后设置仍开着，回首页重新打开。
    await page.goto('/')
    await openSettings(page, '数据与更新')
    const reloaded = page.waitForEvent('load', { timeout: 80_000 })
    await page.getByRole('button', { name: button, exact: true }).click()
    await reloaded
    await expect(page.locator('.home-poster-card').first()).toBeVisible({ timeout: 60_000 })
    expect((await callApi<{ runtime_version: string }>(page, '/version')).runtime_version).toBe(version)
  }

  test('连不上 GitHub 也能切换到另一个已安装的版本，再切换回来，收藏不变', async ({ page }) => {
    test.setTimeout(300_000)
    await page.route('**/api/update/check*', route => route.abort())
    let asked = ''
    page.on('dialog', dialog => { asked = dialog.message(); void dialog.accept() })
    await page.goto('/')
    const { id } = await findMovie(page, 'SNIS-001')
    await callApi(page, `/movies/${id}/tags`, { method: 'POST', body: { tag: 'favorite' } })
    for (const version of ['9.9.7', '9.9.8']) {
      await switchTo(page, `切换到 ${version}`, version)
      expect(asked).toContain('媒体库、观看记录和设置都不会变')
      const favorites = await callApi<{ movies: { id: number }[] }>(page, '/favorites')
      expect(favorites.movies.map(movie => movie.id)).toContain(id)
    }
    await callApi(page, `/movies/${id}/tags/favorite`, { method: 'DELETE' })
  })

  test('DIFF-127 切换到镜像自带的版本，再切换回应用包', async ({ page }) => {
    test.setTimeout(300_000)
    page.on('dialog', dialog => dialog.accept())
    await page.goto('/')
    const { base_version: image } = await callApi<{ base_version: string }>(page, '/version')
    // 相当于第一次用应用包更新之后。
    const root = (await callApi<{ items: { path: string }[] }>(page, '/media-roots')).items[0].path
    fs.writeFileSync(path.join(root, '../../data/releases/previous'), '__base__\n')
    await switchTo(page, `切换到镜像自带的版本（${image}）`, image)
    await switchTo(page, '切换到 9.9.8', '9.9.8')
  })

  // 接着上一条：离开镜像时要记住它。
  test('DIFF-127 从镜像切换到应用包后，还能再换回镜像', { tag: '@image-return' }, async ({ page }) => {
    await page.goto('/')
    const { base_version: image } = await callApi<{ base_version: string }>(page, '/version')
    await openSettings(page, '数据与更新')
    await expect(page.getByRole('button', { name: `切换到镜像自带的版本（${image}）` })).toBeVisible()
  })
})
