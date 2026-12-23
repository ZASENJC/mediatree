import fs from 'node:fs'
import path from 'node:path'
import { expect, test, type Locator, type Page } from '@playwright/test'
import { callApi, findMovie, openSettings } from './helpers'
import { zip } from './zip'

async function openMovieMenu(page: Page, file: string) {
  await page.goto('/')
  const movie = await findMovie(page, file)
  await page.goto(`/folder?${new URLSearchParams({ media_root: movie.media_root, path: movie.folder_levels })}`)
  await page.locator('.media-grid-card').first().click({ button: 'right' })
  return movie
}

const limited = { scraper: 'tmdb', detail: '请求过于频繁，请 30 秒后再试' }

test('手动刮削：有来源出错时说明是哪个、为什么，不再说没有找到', async ({ page }) => {
  let errors: object[] | undefined = [limited, { scraper: 'bangumi', detail: '连接超时' }]
  await page.route('**/api/search-scrape', route => route.fulfill({ json: { results: [], ...(errors && { errors }) } }))
  await openMovieMenu(page, 'ABP123.mp4')
  await page.getByRole('menuitem', { name: '手动刮削' }).click()
  const query = page.getByPlaceholder('搜索关键词')
  await query.fill('芙莉莲')
  await query.press('Enter')
  await expect(page.getByRole('alert').getByRole('listitem'))
    .toHaveText(['TMDB：请求过于频繁，请 30 秒后再试', 'Bangumi：连接超时'])
  await expect(page.getByText('没有找到匹配结果')).toHaveCount(0)

  // 换个关键词就不再显示上一次的错误；都没出错时照旧提示没有找到。
  errors = undefined
  await query.fill('芙莉')
  await expect(page.getByRole('alert')).toHaveCount(0)
  await query.press('Enter')
  await expect(page.getByText('没有找到匹配结果')).toBeVisible()
})

test('手动刮削目录：有结果时也在上方说明出错的来源', async ({ page }) => {
  await page.route('**/api/search-scrape', route => route.fulfill({
    json: { results: [{ source: 'bangumi', source_id: '400602', media_type: 'tv', title: '葬送的芙莉莲' }], errors: [limited] },
  }))
  await page.route('**/api/search-backdrops', route => route.fulfill({ json: { backdrops: [] } }))
  await page.goto('/')
  await page.locator('.home-poster-card', { hasText: '葬送的芙莉莲' }).click({ button: 'right' })
  await page.getByRole('menuitem', { name: '手动刮削' }).click()
  await page.getByPlaceholder('搜索关键词').press('Enter')
  await expect(page.getByRole('alert')).toHaveText('TMDB：请求过于频繁，请 30 秒后再试')
  await expect(page.getByText('共 1 个结果')).toBeVisible()
})

// 上游响应来自 fixtures/upstream 的录制，只有 serve-rust.sh 会回放。
test.describe('真实刮削', { tag: '@replay' }, () => {
  const loaded = (image: Locator) => expect.poll(() => image.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBeGreaterThan(0)

  test('手动刮削一部影片；没有备用封面时可以自己上传', async ({ page }) => {
    const movie = await openMovieMenu(page, 'Sword Art Online')
    await page.getByRole('menuitem', { name: '手动刮削' }).click()
    const dialog = page.locator('.glass-modal')
    await dialog.getByRole('combobox').selectOption('bangumi')
    await dialog.getByPlaceholder('搜索关键词').fill('Sword Art Online')
    await dialog.getByRole('button', { name: '搜索' }).click()
    await dialog.locator('.glass-card', { hasText: '刀剑神域' }).click()
    await expect(page.getByText('刮削完成')).toBeVisible({ timeout: 60_000 })
    expect((await callApi<{ title: string }>(page, `/detail/${movie.id}`)).title).toBe('刀剑神域')

    const card = page.locator('.media-grid-card').first()
    await card.click({ button: 'right' })
    await page.getByRole('menuitem', { name: '更换封面' }).click()
    await expect(dialog.getByText('没有可用的封面或背景图')).toBeVisible()
    const chooser = page.waitForEvent('filechooser')
    await dialog.getByRole('button', { name: '上传本地图片' }).click()
    await (await chooser).setFiles('../fixtures/media/JAV/SNIS-001/poster.jpg')
    await expect(dialog).toHaveCount(0)
    await loaded(card.locator('img').first())
  })

  test('手动刮削整个目录，再更换目录封面', async ({ page }) => {
    await page.goto('/')
    const card = page.locator('.home-poster-card', { hasText: '葬送的芙莉莲' })
    await card.click({ button: 'right' })
    await page.getByRole('menuitem', { name: '手动刮削' }).click()
    const dialog = page.locator('.glass-modal')
    await dialog.getByRole('combobox').selectOption('bangumi')
    await dialog.getByPlaceholder('搜索关键词').fill('葬送的芙莉莲')
    await dialog.getByRole('button', { name: '搜索' }).click()
    await dialog.locator('.glass-card').first().getByRole('link', { name: '应用' }).click()
    await expect(page.getByText(/^已应用: /)).toBeVisible({ timeout: 60_000 })
    for (const file of ['芙莉莲 S01E01.mkv', '芙莉莲 S01E02.mkv']) {
      const { id } = await findMovie(page, file)
      expect((await callApi<{ bangumi_id: string }>(page, `/detail/${id}`)).bangumi_id, file).toBeTruthy()
    }
    await loaded(card.locator('img').first())

    await card.click({ button: 'right' })
    await page.getByRole('menuitem', { name: '更换封面' }).click()
    await dialog.getByRole('img').first().click()
    await expect(page.getByText('封面已更新')).toBeVisible()
    await loaded(card.locator('img').first())
  })

  test('上传插件：不能用的说明原因；装好后启用、用它搜索、停用、删除', async ({ page }) => {
    page.on('dialog', dialog => dialog.accept())
    const upload = async (files: Record<string, string | Buffer>) => page.getByLabel('上传插件')
      .setInputFiles({ name: 'plugin.zip', mimeType: 'application/zip', buffer: zip(files) })
    await page.goto('/')
    const app = path.join((await callApi<{ items: { path: string }[] }>(page, '/media-roots')).items[0].path, '../../app')
    await openSettings(page, '刮削器')
    await upload({ 'plugin.json': JSON.stringify({ name: 'old', entrypoint: 'plugin.py' }), 'plugin.py': '' })
    await expect(page.getByText('插件安装失败：这是旧的 Python 插件，不能安装，请向插件作者索取 Wasm 新版本')).toBeVisible()

    // 借用自带的 Bangumi 插件程序，换一个名字。
    const own = JSON.parse(fs.readFileSync(path.join(app, 'plugins/bangumi/plugin.json'), 'utf8'))
    await upload({
      'plugin.json': JSON.stringify({ ...own, id: 'e2e_plugin', wit: 'mediatree:scraper@1', label: '测试插件', supported_media_types: ['tv'] }),
      [own.entry]: fs.readFileSync(path.join(app, 'plugins/bangumi', own.entry)),
    })
    await expect(page.getByText('插件已安装，默认未启用')).toBeVisible()
    const row = page.locator('.settings-tab-content .flex-wrap', { hasText: 'e2e_plugin' }).last()
    await row.getByRole('button', { name: '启用' }).click()
    await expect(page.getByText('刮削器已启用')).toBeVisible()

    await openMovieMenu(page, 'Sword Art Online')
    await page.getByRole('menuitem', { name: '手动刮削' }).click()
    const dialog = page.locator('.glass-modal')
    await dialog.getByRole('combobox').selectOption('e2e_plugin')
    await dialog.getByPlaceholder('搜索关键词').fill('Sword Art Online')
    await dialog.getByRole('button', { name: '搜索' }).click()
    await expect(dialog.locator('.glass-card', { hasText: '刀剑神域' })).toBeVisible()

    await page.goto('/')
    await openSettings(page, '刮削器')
    await row.getByRole('button', { name: '停用' }).click()
    await expect(page.getByText('刮削器已停用')).toBeVisible()
    await row.getByRole('button', { name: '删除' }).click()
    await expect(page.getByText('刮削器已删除')).toBeVisible()
    await expect(page.getByText('测试插件')).toHaveCount(0)
  })
})
