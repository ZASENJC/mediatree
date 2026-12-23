import { expect, test, type Page } from '@playwright/test'
import { callApi, findMovie, supports } from './helpers'

const LIBRARY = '/平铺电影'

async function openLibrary(page: Page) {
  await page.goto('/')
  const { items } = await callApi<{ items: { path: string }[] }>(page, '/media-roots')
  const library = items.find(item => item.path.endsWith(LIBRARY))!.path
  await page.evaluate(path => localStorage.setItem('mediatree_library', path), library)
  await page.goto('/?sort=name')
  await expect(page.locator('.home-poster-card', { hasText: '电影合集' })).toBeVisible()
  return library
}

test.describe('DIFF-122 没有按文件夹整理的影片', () => {
  test('根目录的影片在首页排在文件夹后面，可以打开，右键菜单和文件夹页一样', async ({ page }) => {
    await openLibrary(page)
    const section = page.getByRole('region', { name: '未归入文件夹的影片' })
    if (!await supports(page, '/loose-movies')) {
      await expect(page.getByRole('alert')).toHaveCount(0)
      await expect(section).toHaveCount(0)
      return
    }
    const cards = section.locator('.media-grid-card')
    await expect(page.locator('.home-poster-card')).toHaveCount(1)
    await expect(cards).toHaveCount(2)
    await expect(section).toContainText('沙丘')
    await expect(section).toContainText('攻壳机动队')

    await cards.first().click({ button: 'right' })
    await expect(page.getByRole('menuitem')).toHaveText(['重新刮削', '手动刮削', '更换封面', '编辑信息', '删除'])
    // 菜单出现在点击的位置附近，并且全部在屏幕内。
    await expect(page.getByRole('menu')).toBeInViewport({ ratio: 1 })
    const [menu, card] = [await page.getByRole('menu').boundingBox(), await cards.first().boundingBox()]
    expect(Math.abs(menu!.x - card!.x - card!.width / 2)).toBeLessThan(card!.width)
    await page.mouse.click(5, 5)
    await expect(page.getByRole('menu')).toHaveCount(0)

    // 改了片名，卡片马上跟着变。
    await cards.first().click({ button: 'right' })
    await page.getByRole('menuitem', { name: '编辑信息' }).click()
    await page.locator('.glass-modal input').first().fill('改过的片名')
    await page.locator('.glass-modal').getByRole('button', { name: '保存' }).click()
    await expect(section).toContainText('改过的片名')

    await section.locator('.media-grid-card', { hasText: '改过的片名' }).click()
    await expect(page).toHaveURL(/\/detail\/\d+$/)
    await page.goBack()
    await expect(cards).toHaveCount(2)
  })

  test('混放几部电影的文件夹显示文件夹名，每张卡片用自己的片名和封面', { tag: '@replay' }, async ({ page }) => {
    const library = await openLibrary(page)
    // 上游响应来自录制，令牌只用来通过“是否已填写”的检查。
    await callApi(page, '/config', { method: 'POST', body: { tmdb_access_token: 'recorded' } })
    for (const [file, sourceId] of [['合集/千与千寻', '129'], ['合集/沙丘2', '693134']]) {
      const { id } = await findMovie(page, file)
      await callApi(page, `/movies/${id}/manual-scrape`, {
        method: 'POST',
        body: { query: file, source_id: sourceId, media_type: 'movie', scraper: 'tmdb_movie' },
      })
      await expect.poll(async () => (await callApi<{ cover_local: string }>(page, `/detail/${id}`)).cover_local, { timeout: 20_000 }).toBeTruthy()
    }
    await callApi(page, '/config', { method: 'POST', body: { tmdb_access_token: '' } })

    await page.goto(`/folder?${new URLSearchParams({ media_root: library, path: '电影合集', sort: 'name' })}`)
    await expect(page.getByRole('heading', { level: 1 })).toHaveText('电影合集')
    await expect(page.getByText('2 部影片', { exact: true })).toBeVisible()
    await expect(page.getByRole('button', { name: '更多' })).toHaveCount(0)
    const cards = page.locator('.media-grid-card')
    await expect(cards).toHaveText([/千与千寻/, /沙丘2/])
    const images = cards.locator('img')
    await expect.poll(() => images.evaluateAll(all => all.every(image => (image as HTMLImageElement).naturalWidth > 0))).toBe(true)
    const sources = await images.evaluateAll(all => all.map(image => (image as HTMLImageElement).src))
    expect(new Set(sources).size).toBe(2)
  })
})
