import { expect, test, type Page } from '@playwright/test'
import { findMovie } from './helpers'

async function openMovieMenu(page: Page, file: string) {
  await page.goto('/')
  const movie = await findMovie(page, file)
  await page.goto(`/browse?${new URLSearchParams({ media_root: movie.media_root, folder: movie.folder_levels })}`)
  await page.locator('.browse-page .media-grid-card').first().click({ button: 'right' })
  return movie
}

const limited = { scraper: 'tmdb', detail: '请求过于频繁，请 30 秒后再试' }

test('手动刮削：有来源出错时说明是哪个、为什么，不再说没有找到', async ({ page }) => {
  let errors: object[] | undefined = [limited, { scraper: 'bangumi', detail: '连接超时' }]
  await page.route('**/api/search-scrape', route => route.fulfill({ json: { results: [], ...(errors && { errors }) } }))
  await openMovieMenu(page, 'ABP123.mp4')
  await page.getByRole('button', { name: '手动刮削' }).click()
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
  await page.getByRole('button', { name: '手动刮削' }).click()
  await page.getByPlaceholder('搜索关键词').press('Enter')
  await expect(page.getByRole('alert')).toHaveText('TMDB：请求过于频繁，请 30 秒后再试')
  await expect(page.getByText('共 1 个结果')).toBeVisible()
})
