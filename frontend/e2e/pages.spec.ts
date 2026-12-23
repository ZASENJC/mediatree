import { expect, test, type Page } from '@playwright/test'
import { callApi, chooseTranscode, findMovie, keepUnwatched, openSettings, PASSWORD, supports, USER, type MovieRow } from './helpers'

test.describe('登录', () => {
  test.use({ storageState: { cookies: [], origins: [] } })

  test('未登录打开深链接时显示登录页，密码不对有提示，登录后回到原来的页面', async ({ page }) => {
    await page.goto('/favorites')
    await page.getByPlaceholder('输入账号').fill(USER)
    await page.getByPlaceholder('输入密码').fill('wrong-password')
    await page.getByRole('button', { name: '登录' }).click()
    await expect(page.getByRole('alert')).toBeVisible()

    await page.getByPlaceholder('输入密码').fill(PASSWORD)
    await page.getByRole('button', { name: '登录' }).click()
    await expect(page.getByRole('button', { name: '设置', exact: true })).toBeVisible()
    await expect(page).toHaveURL(/\/favorites$/)
  })
})

test('首页显示媒体库里的文件夹，点开进入文件夹页', async ({ page }) => {
  await page.goto('/')
  const card = page.locator('.home-poster-card', { hasText: '葬送的芙莉莲' })
  await expect(card).toBeVisible()
  await card.click()
  await expect(page).toHaveURL(/\/folder\?/)
  await expect(page.locator('.folder-episode-grid .media-grid-card')).not.toHaveCount(0)
})

test('文件夹页可以排序，点影片进入详情，返回后还在原文件夹', async ({ page }) => {
  await keepUnwatched(page)
  const root = await mediaRoot(page, '/Edge Cases')
  await page.goto(`/folder?${new URLSearchParams({ path: '同目录双集', media_root: root })}`)
  const cards = page.locator('.folder-episode-grid .media-grid-card')
  await expect(cards).toHaveCount(2)
  await cards.first().click()
  await expect(page).toHaveURL(/\/detail\/\d+/)
  await page.getByRole('button', { name: '返回' }).click()
  await expect(cards).toHaveCount(2)
})

test('从文件夹或影片返回时，回到原来的滚动位置', async ({ page }) => {
  await keepUnwatched(page)
  await page.setViewportSize({ width: 900, height: 420 })
  // 数据晚一点到，页面一开始不够高。
  await page.route(/\/api\/(folders|movies|loose-movies|folder-movies)\b/, async route => {
    await new Promise(resolve => setTimeout(resolve, 300))
    await route.continue()
  })
  const root = await mediaRoot(page, '/Edge Cases')
  const folder = `/folder?${new URLSearchParams({ path: '同目录双集', media_root: root })}`
  // 加载时的占位块也是 .media-grid-card，但不能点。
  const cards = '.media-grid-card.cursor-pointer'
  for (const url of ['/', '/browse', folder]) {
    await page.goto(url)
    // 点击前浏览器会把卡片滚进屏幕，以点击那一刻的位置为准。
    await page.evaluate(() => window.addEventListener('click', () =>
      sessionStorage.setItem('e2e_scroll', String(Math.round(window.scrollY))), { capture: true }))
    const pathname = () => page.evaluate(() => window.location.pathname)
    const from = await pathname()
    await page.locator(cards).last().click()
    await expect.poll(pathname).not.toBe(from)
    const before = Number(await page.evaluate(() => sessionStorage.getItem('e2e_scroll')))
    expect(before, `${url} 要能滚动`).toBeGreaterThan(50)
    await page.goBack()
    await expect(page.locator(cards).last()).toBeVisible()
    await expect.poll(() => page.evaluate(() => Math.round(window.scrollY)), { message: `${url} 返回后的位置` }).toBe(before)
  }
})

test('首页改了文件夹，进去就是新内容；在详情页收藏后回来再进也是', async ({ page }) => {
  await page.goto('/')
  const card = page.locator('.home-poster-card', { hasText: '葬送的芙莉莲' })
  const episodes = page.locator('.folder-episode-grid .media-grid-card.cursor-pointer')
  const watched = episodes.getByTitle('已看', { exact: true })
  const openFolder = async () => {
    await card.locator('.home-poster-cover').click({ position: { x: 20, y: 60 } })
    await expect(episodes).not.toHaveCount(0)
  }
  // 先进一次，让文件夹页记住旧内容。
  await openFolder()
  const count = await episodes.count()
  await expect(watched).toHaveCount(0)
  await page.goBack()

  await card.click({ button: 'right' })
  await page.getByRole('menuitem', { name: '编辑信息' }).click()
  await page.locator('.glass-modal input').first().fill('葬送的芙莉莲（改）')
  await page.locator('.glass-modal').getByRole('button', { name: '保存' }).click()
  await expect(card).toContainText('葬送的芙莉莲（改）')
  await card.hover()
  await card.getByRole('button', { name: '标记已看' }).click()
  await expect(card.getByRole('button', { name: '取消已看' })).toBeVisible()
  await openFolder()
  await expect(page.locator('main')).toContainText('葬送的芙莉莲（改）')
  await expect(watched).toHaveCount(count)

  const favorite = (name: string) => page.getByRole('button', { name, exact: true })
  await episodes.first().click()
  await favorite('收藏').click()
  await expect(favorite('已收藏')).toBeVisible()
  await page.goBack()
  await episodes.first().click()
  await expect(favorite('已收藏')).toBeVisible()
  await favorite('已收藏').click()
  await expect(favorite('收藏')).toBeVisible()

  // 反过来：在文件夹页取消已看，回到首页也跟着变。
  await page.goBack()
  await episodes.first().hover()
  const saved = page.waitForResponse(res => res.request().method() !== 'GET' && res.url().includes('/watched'))
  await episodes.first().getByRole('button', { name: '取消已看' }).click()
  await saved
  await expect(watched).toHaveCount(count - 1)
  await page.goBack()
  await expect(card.getByRole('button', { name: '标记已看' })).toBeAttached()
  await expect(card.getByTitle('未观看 1 集')).toBeVisible()

  // 在文件夹页改标题，当前页也要跟着变。
  await openFolder()
  await episodes.first().click({ button: 'right' })
  await page.getByRole('menuitem', { name: '编辑信息' }).click()
  await page.locator('.glass-modal input').first().fill('葬送的芙莉莲 第一集（改）')
  await page.locator('.glass-modal').getByRole('button', { name: '保存' }).click()
  await expect(page.locator('.folder-episode-grid')).toContainText('葬送的芙莉莲 第一集（改）')
})

test('不存在的影片显示未找到', async ({ page }) => {
  await page.goto('/detail/99999999')
  await expect(page.getByText('影片未找到')).toBeVisible()
})

test('详情页能播放，离开后进度已保存', async ({ page }) => {
  await page.goto('/')
  const movie = await findMovie(page, 'ABP123.mp4')
  await callApi(page, `/progress/${movie.id}`, { method: 'POST', body: { position: 0, duration: 2 } })

  // 从列表点进去，“返回”才是应用内跳转，走的是播放器卸载时的保存。
  await page.goto(`/browse?${new URLSearchParams({ media_root: movie.media_root, folder: movie.folder_levels })}`)
  await page.locator('.browse-page .media-grid-card').first().click()
  await expect(page).toHaveURL(new RegExp(`/detail/${movie.id}$`))
  const video = page.locator('video.art-video')
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
  // 测试视频只有 2 秒，可能已经播完，所以跳回中间再离开。
  await video.evaluate(async (el: HTMLVideoElement) => {
    el.pause()
    el.currentTime = 1
    await new Promise(resolve => el.addEventListener('seeked', resolve, { once: true }))
  })
  await page.getByRole('button', { name: '返回' }).click()
  await expect.poll(async () => (await callApi<{ position: number }>(page, `/progress/${movie.id}`)).position).toBeGreaterThan(0.5)
})

test('播放器菜单里选转码，改用转码流继续播放', async ({ page }) => {
  let sendTracks = () => {}
  const opened = new Promise<void>(resolve => { sendTracks = resolve })
  await page.route('**/api/subtitle-tracks/*', async route => {
    await opened
    await route.continue()
  })
  await page.goto('/')
  const movie = await findMovie(page, 'ABP123.mp4')
  await page.goto(`/detail/${movie.id}`)
  const video = page.locator('video.art-video')
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
  await page.locator('.art-video-player').hover()
  await page.locator('.art-control-setting').click()
  await page.locator('.art-settings').getByText('转码', { exact: true }).click()
  // 这时字幕列表才到，不能把用户踢回菜单第一层。
  const tracks = page.waitForResponse('**/api/subtitle-tracks/*')
  sendTracks()
  await tracks
  await page.waitForTimeout(300)
  await page.locator('.art-settings').getByText('完整转码').click()
  await expect(video).toHaveAttribute('src', /transcode/)
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
})

/** 测试视频只有 2 秒：时长说成 20 分钟，转码流一律从头给。 */
async function pretendLong(page: Page, playsDirectly = false) {
  await page.route('**/api/media-info/*', async route => {
    const response = await route.fetch()
    const info = await response.json()
    // 直连能播时，视频自己的时长会盖掉它，所以等视频先读完。
    if (playsDirectly) await page.waitForFunction(() => (document.querySelector<HTMLVideoElement>('video.art-video')?.readyState ?? 0) > 0)
    await route.fulfill({ response, json: { ...info, duration: 1200 } })
  })
  await page.route(/\/api\/stream\/.*transcode/, route => route.continue({ url: route.request().url().replace(/start=[\d.]+/, 'start=0') }))
}

test('要转码的影片也从上次的位置继续，在别的设备上看过也算', async ({ page }) => {
  await pretendLong(page)
  await page.route('**/api/progress/*', route => (route.request().method() === 'GET'
    ? route.fulfill({ json: { position: 700, played: false, progress_percent: 58 } })
    : route.fulfill({ json: { ok: true, played: false, progress_percent: 58 } })))
  await page.goto('/')
  await page.goto(`/detail/${(await findMovie(page, '芙莉莲 S01E01.mkv')).id}`)
  await expect(page.locator('video.art-video')).toHaveAttribute('src', /transcode=1&start=700\.000/, { timeout: 60_000 })
  await expect(page.locator('.art-control-time')).toHaveText(/^\s*11:4\d \/ 20:00/)
})

test('转码播放时按整部影片显示时间和跳转', async ({ page }) => {
  await pretendLong(page, true)
  await page.goto('/')
  const movie = await findMovie(page, 'ABP123.mp4')
  await page.goto(`/detail/${movie.id}`)
  const video = page.locator('video.art-video')
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
  const rate = () => video.evaluate((el: HTMLVideoElement) => el.playbackRate)
  await video.evaluate((el: HTMLVideoElement) => { el.playbackRate = 2 })
  await chooseTranscode(page, '完整转码')
  await expect(video).toHaveAttribute('src', /transcode/)
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
  expect(await rate()).toBe(2)
  await expect(page.locator('.art-control-time')).toHaveText(/\/ 20:00/)

  const bar = (await page.locator('.art-control-progress').boundingBox())!
  await page.mouse.click(bar.x + bar.width / 2, bar.y + bar.height / 2)
  await expect(video).toHaveAttribute('src', /start=(59\d|60\d)\./)
  await expect(page.locator('.art-control-time')).toHaveText(/^\s*(09:5\d|10:0\d) \/ 20:00/)
})

test('播放到结尾：记为看完，下次从头开始', async ({ page }) => {
  await page.goto('/')
  const movie = await findMovie(page, '单视频.mkv')
  const state = async () => {
    const { tags } = await callApi<{ tags: string[] }>(page, `/detail/${movie.id}`)
    const { position } = await callApi<{ position: number }>(page, `/progress/${movie.id}`)
    return { watched: tags.includes('watched'), position }
  }
  await callApi(page, `/progress/${movie.id}`, { method: 'POST', body: { position: 1, duration: 100 } })
  expect(await state()).toEqual({ watched: false, position: 1 })

  await page.goto(`/detail/${movie.id}`)
  const video = page.locator('video.art-video')
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.ended), { timeout: 60_000 }).toBe(true)
  await expect.poll(state).toEqual({ watched: true, position: 0 })
  await page.goBack()
  // 视频只有 2 秒，所以记下开始播放那一刻的位置。
  await page.addInitScript(() => document.addEventListener('playing', event => {
    document.documentElement.dataset.startedAt ??= String((event.target as HTMLVideoElement).currentTime)
  }, true))
  await page.goto(`/detail/${movie.id}`)
  const startedAt = page.locator('html[data-started-at]')
  await expect(startedAt).toHaveCount(1, { timeout: 60_000 })
  expect(Number(await startedAt.getAttribute('data-started-at'))).toBeLessThan(1)
})

for (const place of ['普通窗口', '网页全屏']) {
  test(`选集菜单（${place}）：显示进度，点另一集就切换并播放`, async ({ page }) => {
    await pretendLong(page, true)
    await page.goto('/')
    const first = await findMovie(page, '葬送的芙莉莲 S01E01.mkv')
    const { movies } = await callApi<{ movies: MovieRow[] }>(page, `/movies?${new URLSearchParams({ folder: first.folder_levels, media_root: first.media_root, limit: '50' })}`)
    const second = movies.find(movie => movie.id !== first.id)!
    await callApi(page, `/progress/${first.id}`, { method: 'POST', body: { position: 0, duration: 1200 } })
    // 列表里的百分比按资料里的片长（分钟）算。
    await callApi(page, `/movies/${second.id}`, { method: 'PUT', body: { duration: 20 } })
    await callApi(page, `/progress/${second.id}`, { method: 'POST', body: { position: 480, duration: 1200 } })

    await page.goto(`/detail/${first.id}`)
    const player = page.locator('.art-video-player')
    const video = page.locator('video.art-video')
    const info = page.locator('.detail-info-stack')
    await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.currentTime), { timeout: 60_000 }).toBeGreaterThan(0)
    await expect(info).toContainText('Episode 1')
    await expect.poll(() => page.title()).toContain('S01E01')
    await player.hover()
    if (place === '网页全屏') {
      await page.locator('.art-control-fullscreenWeb').click()
      await expect(player).toHaveClass(/art-fullscreen-web/)
      await player.hover({ position: { x: 300, y: 300 } })
    }

    await page.getByRole('button', { name: '选集' }).click()
    // 鼠标不动也不能自己收起。
    await page.waitForTimeout(4000)
    const items = page.locator('.player-episode-menu button')
    await expect(items).toHaveCount(movies.length)
    await expect(page.locator('.player-episode-count')).toHaveText(String(movies.length))
    await expect(page.locator('.player-episode-menu [aria-current]')).toHaveCount(1)
    const other = items.filter({ hasText: '40%' })
    await expect(other).toHaveCount(1)
    await expect(other).not.toHaveAttribute('aria-current')

    const saved = page.waitForResponse(res => res.request().method() === 'POST' && res.url().includes(`/api/progress/${first.id}`))
    await other.click()
    expect((await saved).ok()).toBe(true)
    await expect(page).toHaveURL(new RegExp(`/detail/${second.id}$`))
    await expect(info).toContainText('Episode 2')
    await expect(video).toHaveAttribute('src', new RegExp(`/api/stream/${second.id}\\b`))
    await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.currentTime), { timeout: 60_000 }).toBeGreaterThan(0)
    await expect.poll(() => page.title()).toContain('S01E02')
    await expect(page.locator('.art-video-player'), '旧播放器不能留在页面上').toHaveCount(1)
    await page.goBack()
    await expect(info).toContainText('Episode 1')
    await page.unrouteAll({ behavior: 'ignoreErrors' })
  })
}

test('收藏后出现在收藏页，取消后消失', async ({ page }) => {
  await page.goto('/')
  // 收藏页只显示当前媒体库（建号时选的 Anime）。
  const movie = await findMovie(page, 'Movie [tmdbid=603].mkv')
  await callApi(page, `/movies/${movie.id}/tags/favorite`, { method: 'DELETE' }).catch(() => {})
  await page.goto(`/detail/${movie.id}`)
  await page.getByRole('button', { name: '收藏', exact: true }).click()
  await expect(page.getByRole('button', { name: '已收藏' })).toBeVisible()

  await page.getByRole('link', { name: '收藏' }).first().click()
  const card = page.locator('.favorites-page .media-grid-card')
  await expect(card).toHaveCount(1)
  await card.hover()
  await card.getByRole('button', { name: '取消收藏' }).click()
  await expect(page.getByText('还没有收藏影片')).toBeVisible()
})

test('搜索能找到影片并跳转，慢的旧结果不会盖掉新结果', async ({ page }) => {
  await page.route('**/api/search?*', async route => {
    if (new URL(route.request().url()).searchParams.get('q') === 'Sw') await new Promise(resolve => setTimeout(resolve, 1500))
    await route.continue().catch(() => {})
  })
  await page.goto('/')
  await page.getByRole('button', { name: '展开搜索' }).click()
  const input = page.getByRole('textbox', { name: '搜索' })
  await input.fill('Sw')
  await page.waitForTimeout(500)
  await input.fill('Movie')
  const result = page.getByRole('banner').getByText(/Movie/).first()
  await expect(result).toBeVisible()
  await page.waitForTimeout(1500)
  await expect(result).toBeVisible()
  await result.click()
  await expect(page).toHaveURL(/\/detail\/\d+/)
})

test('设置页：标签可切换，新功能入口与后端一致', async ({ page }) => {
  await page.goto('/')
  const [hasTasks, hasModules, hasSchedule] = [
    await supports(page, '/tasks'), await supports(page, '/modules'), await supports(page, '/backup/schedule'),
  ]
  await openSettings(page, '媒体库')
  await expect(page.locator('.settings-library-card')).not.toHaveCount(0)

  await expect(page.getByRole('tab', { name: '任务中心' })).toHaveCount(hasTasks ? 1 : 0)
  await expect(page.getByRole('tab', { name: '服务状态' })).toHaveCount(hasModules ? 1 : 0)

  await page.getByRole('tab', { name: '数据与更新' }).click()
  await expect(page.getByRole('heading', { name: '自动备份' })).toHaveCount(hasSchedule ? 1 : 0)

  await page.keyboard.press('Escape')
  await expect(page.getByRole('dialog', { name: '设置' })).toHaveCount(0)
})

test('重新扫描能看到结束状态', async ({ page }) => {
  await page.goto('/')
  await openSettings(page, '媒体库')
  const card = page.locator('.settings-library-card', { hasText: 'Edge Cases' })
  await card.getByRole('button', { name: '重新扫描' }).click()
  await expect(card.getByText(/刮削完成|扫描完成/)).toBeVisible({ timeout: 60_000 })
  await expect(card.getByRole('button', { name: '重新扫描' })).toBeEnabled()

  // 磁盘没挂载时保留了记录，要说明原因。
  await page.route('**/api/scan?*', async route => {
    const response = await route.fetch()
    const media_root = new URL(route.request().url()).searchParams.get('media_root')
    await route.fulfill({ response, json: { total: 0, roots: [{ media_root, cleanup_skipped: 'media root is missing (mount unavailable?)' }] } })
  })
  await card.getByRole('button', { name: '重新扫描' }).click()
  await expect(card.getByText('找不到媒体库的文件夹，影片记录已保留。请检查磁盘是否已挂载，然后重新扫描。')).toBeVisible({ timeout: 60_000 })
})

test('切换主题立即生效，刷新后保留', async ({ page }) => {
  await page.goto('/')
  await openSettings(page, '通用')
  const html = page.locator('html')
  const before = await html.getAttribute('data-mediatree-theme')
  await page.locator('.settings-theme-card:not(.is-active)').first().getByRole('button', { name: '切换' }).click()
  await expect(html).not.toHaveAttribute('data-mediatree-theme', before!)
  const after = await html.getAttribute('data-mediatree-theme')
  await page.goto('/')
  await expect(html).toHaveAttribute('data-mediatree-theme', after!)
})

async function mediaRoot(page: import('@playwright/test').Page, suffix: string): Promise<string> {
  await page.goto('/')
  const { items } = await callApi<{ items: { path: string }[] }>(page, '/media-roots')
  return items.find(item => item.path.endsWith(suffix))!.path
}
