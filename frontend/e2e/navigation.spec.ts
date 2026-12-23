import { expect, test, type Page } from '@playwright/test'
import { callApi, findMovie, keepUnwatched, type MovieRow } from './helpers'

/** 停在同一个页面、只换网址参数的跳转：内容必须换成新的。 */

interface Seen { id: number; position: number }

/** 记下每次保存的进度属于哪一部；`hold` 里的影片不给视频，它名下就不该有进度。 */
async function watchProgress(page: Page, hold: Set<number>) {
  await keepUnwatched(page)
  const seen: Seen[] = []
  await page.route('**/api/progress/*', async route => {
    const request = route.request()
    if (request.method() !== 'POST') return route.continue().catch(() => {})
    seen.push({ id: Number(new URL(request.url()).pathname.split('/').pop()), position: request.postDataJSON().position })
    await route.fulfill({ json: { ok: true, played: false, progress_percent: 0 } }).catch(() => {})
  })
  await page.route('**/api/stream/*', route => (
    hold.has(Number(new URL(route.request().url()).pathname.split('/').pop())) ? route.abort() : route.continue()
  ))
  return seen
}

/** 播放页上的视频、标题、字幕、收藏状态都属于这一部。 */
async function expectPlaying(page: Page, movie: MovieRow, tabTitle: string, favorite: boolean) {
  await expect(page).toHaveURL(new RegExp(`/detail/${movie.id}$`))
  await expect(page.locator('video.art-video')).toHaveAttribute('src', new RegExp(`/api/stream/${movie.id}\\b`), { timeout: 60_000 })
  await expect(page.locator('video.art-video')).toHaveCount(1)
  await expect.poll(() => page.title()).toContain(tabTitle)
  await expect(page.locator('.detail-info-stack').getByRole('button', { name: favorite ? '已收藏' : '收藏', exact: true })).toBeVisible()
}

test('播放页换到另一部：内容全部换掉，进度记在各自名下', async ({ page }) => {
  await page.goto('/')
  const first = await findMovie(page, '葬送的芙莉莲 S01E01.mkv')
  const second = await findMovie(page, '葬送的芙莉莲 S01E02.mkv')
  const params = new URLSearchParams({ folder: '葬送的芙莉莲', media_root: first.media_root, include_movies: '1' })
  const specials = await callApi<{ movies: MovieRow[] }>(page, `/folder/specials?${params}`)
  const extra = specials.movies.find(movie => movie.path.includes('NCED'))!
  // 样本里花絮放在上一层目录，这里让每一集下面都列出来。
  await page.route('**/api/folder/specials?*', route => route.fulfill({ json: specials }))
  await callApi(page, `/movies/${first.id}/tags`, { method: 'POST', body: { tag: 'favorite' } })

  const hold = new Set<number>()
  const seen = await watchProgress(page, hold)
  const video = page.locator('video.art-video')
  const leave = async (from: MovieRow, to: MovieRow, go: () => Promise<unknown>) => {
    // 停在 1 秒以后；刚打开时可能正在改用转码流，要等它换完。
    await expect.poll(() => video.evaluate((el: HTMLVideoElement) => {
      if (el.readyState < 2 || el.seeking) return false
      el.pause()
      if (el.currentTime < 1) el.currentTime = 1.2
      return el.currentTime >= 1 && !el.seeking
    }), { intervals: [700], timeout: 60_000 }).toBe(true)
    await page.waitForTimeout(700)
    hold.add(to.id)
    seen.length = 0
    const tracks = page.waitForRequest(request => request.url().includes(`/api/subtitle-tracks/${to.id}`))
    await go()
    await tracks
    await expect.poll(() => seen.some(item => item.id === from.id && item.position >= 1)).toBe(true)
    await page.waitForTimeout(1500)
    expect(seen.filter(item => item.id !== from.id), '上一部的进度不能记到新的那一部').toEqual([])
    hold.delete(to.id)
  }

  await page.goto(`/detail/${first.id}`)
  await expectPlaying(page, first, 'S01E01', true)

  await leave(first, second, async () => {
    await page.locator('.art-video-player').hover()
    await page.getByRole('button', { name: '选集' }).click()
    await page.locator('.player-episode-menu button', { hasText: 'S01E02' }).click()
  })
  await expectPlaying(page, second, 'S01E02', false)

  await page.goBack()
  await expectPlaying(page, first, 'S01E01', true)
  await leave(first, second, () => page.goForward())
  await expectPlaying(page, second, 'S01E02', false)
  await page.goBack()
  await expectPlaying(page, first, 'S01E01', true)

  await leave(first, extra, async () => {
    await page.getByRole('button', { name: /花絮/ }).click()
    await page.getByRole('button', { name: /NCED/ }).click()
  })
  await expectPlaying(page, extra, 'NCED', false)
  await page.goBack()
  await expectPlaying(page, first, 'S01E01', true)

  await leave(first, second, async () => {
    await page.getByRole('button', { name: '展开搜索' }).click()
    await page.getByRole('textbox', { name: '搜索' }).fill('葬送的芙莉莲')
    // 两集的片名和编号都一样，按地址认。
    await page.getByRole('banner').locator(`a[href="/detail/${second.id}"]`).click()
  })
  await page.reload()
  await expectPlaying(page, second, 'S01E02', false)

  await page.goto(`/detail/${first.id}`)
  await expectPlaying(page, first, 'S01E01', true)
  await callApi(page, `/movies/${first.id}/tags/favorite`, { method: 'DELETE' })
})

/** 打开过的地址都留在同一个页面里：直接改地址栏历史，相当于按前进后退。 */
const goBack = (page: Page, steps: number) => page.evaluate(delta => history.go(delta), -steps)

test('文件夹页：切换季和花絮、换到另一个文件夹、打开设置，内容都跟着网址', async ({ page }) => {
  await page.goto('/')
  const cards = page.locator('.folder-episode-grid .media-grid-card')
  const heading = page.locator('.folder-content-layer')
  const open = (name: string) => page.locator('.home-poster-card', { hasText: name }).first().click()

  await open('葬送的芙莉莲')
  await expect(cards).toHaveCount(2)
  await page.getByRole('button', { name: /^花絮/ }).click()
  await expect(page).toHaveURL(/specials=1/)
  await expect(heading).toContainText('个花絮')
  await expect(cards.filter({ hasText: 'NCED' })).toHaveCount(1)
  await page.getByRole('button', { name: 'Season 1 (2)' }).click()
  await expect(page).toHaveURL(/season=/)
  await expect(cards.filter({ hasText: 'NCED' })).toHaveCount(0)
  await expect(cards).toHaveCount(2)

  // 打开设置时，底下还是这个文件夹，也不重新读取。
  const reads: string[] = []
  page.on('request', request => { if (/\/api\/movies\?/.test(request.url())) reads.push(request.url()) })
  await page.getByRole('button', { name: '设置', exact: true }).click()
  await expect(page.getByRole('dialog', { name: '设置' })).toBeVisible()
  await expect(cards).toHaveCount(2)
  await page.goBack()
  await expect(cards).toHaveCount(2)
  expect(reads).toEqual([])

  await page.getByRole('link', { name: '首页' }).click()
  await open('Sword Art Online')
  await expect(cards).toHaveCount(1)
  await goBack(page, 2)
  await expect(page).toHaveURL(new RegExp(encodeURIComponent('葬送的芙莉莲')))
  await expect(cards).toHaveCount(2)
  await goBack(page, -2)
  await expect(page).toHaveURL(/Sword/)
  await expect(cards).toHaveCount(1)

  const { items } = await callApi<{ items: { path: string }[] }>(page, '/media-roots')
  const edge = items.find(item => item.path.endsWith('/Edge Cases'))!.path
  await page.goto(`/folder?${new URLSearchParams({ path: '跳过目录', media_root: edge })}`)
  await expect(cards).toHaveCount(2)
  await page.getByRole('button', { name: '正常子目录 (1)' }).click()
  await expect(cards).toHaveCount(1)
  await page.getByRole('button', { name: '全部 (2)' }).click()
  await expect(cards).toHaveCount(2)
})

test('首页、浏览页、收藏页、健康检查页：网址参数变了就换内容，返回后还在', async ({ page }) => {
  await page.goto('/')
  const movie = await findMovie(page, '葬送的芙莉莲 S01E01.mkv')
  const names = page.locator('.home-poster-card')
  const chooseSort = async (label: string) => {
    await page.getByRole('button', { name: /^排序方式/ }).click()
    await page.getByRole('menuitemradio', { name: label, exact: true }).click()
  }

  await expect(names).not.toHaveCount(0)
  await chooseSort('名称')
  await expect(page).toHaveURL(/\?sort=name/)
  await expect(names.last()).toContainText('Movie')
  const sorted = await names.allTextContents()
  await names.first().click()
  await expect(page).toHaveURL(/\/folder\?/)
  await page.goBack()
  await expect(page).toHaveURL(/\?sort=name/)
  await expect(names).toHaveText(sorted)

  // 浏览页：从某位演员的影片点回“浏览”，要显示全部影片。
  await page.goto(`/browse?${new URLSearchParams({ staff: '没有这个人' })}`)
  await expect(page.getByRole('heading', { name: 'Staff: 没有这个人' })).toBeVisible()
  await expect(page.getByText('共 0 部')).toBeVisible()
  await page.getByRole('link', { name: '浏览' }).click()
  await expect(page.getByRole('heading', { name: '全部影片' })).toBeVisible()
  await expect(page.getByText('共 0 部')).toHaveCount(0)
  await page.goBack()
  await expect(page.getByRole('heading', { name: 'Staff: 没有这个人' })).toBeVisible()

  await callApi(page, `/movies/${movie.id}/tags`, { method: 'POST', body: { tag: 'favorite' } })
  await page.goto('/favorites')
  const reads = page.waitForRequest(request => /\/api\/favorites\?.*sort=name/.test(request.url()))
  await chooseSort('名称')
  await reads
  await expect(page).toHaveURL(/\/favorites\?sort=name/)
  await names.first().click()
  await expect(page).toHaveURL(/\/detail\/\d+$/)
  await page.goBack()
  await expect(page).toHaveURL(/\/favorites\?sort=name/)
  await expect(names).toHaveCount(1)
  await callApi(page, `/movies/${movie.id}/tags/favorite`, { method: 'DELETE' })

  const counts = { duplicates: 0, missing_episodes: 0, unscraped: 1, missing_cover: 1, pending_review: 0 }
  const item = { id: movie.id, title: '葬送的芙莉莲', code: movie.code, path: 'S01E01.mkv' }
  await page.route('**/api/library/health?*', route => route.fulfill({
    json: { media_root: new URL(route.request().url()).searchParams.get('media_root'), counts, duplicates: [], missing_episodes: [], unscraped: [item], missing_cover: [item], pending_review: [] },
  }))
  await page.goto('/library-health')
  await page.getByRole('tab', { name: /缺封面/ }).click()
  await expect(page).toHaveURL(/type=missing_cover/)
  await page.getByRole('link', { name: /葬送的芙莉莲/ }).click()
  await expect(page).toHaveURL(new RegExp(`/detail/${movie.id}$`))
  await page.goBack()
  await expect(page.getByRole('tab', { selected: true })).toHaveText(/缺封面/)
  const library = page.waitForRequest(request => {
    const url = new URL(request.url())
    return url.pathname === '/api/library/health' && url.searchParams.get('media_root')!.endsWith('/Edge Cases')
  })
  await page.getByLabel('选择媒体库').selectOption({ label: 'Edge Cases' })
  await library
  await expect(page).toHaveURL(/Edge\+Cases/)
})
