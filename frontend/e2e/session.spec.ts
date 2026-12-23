import { expect, test, type Page } from '@playwright/test'
import { findMovie, PASSWORD, USER } from './helpers'

/** 当作别的设备刚改过密码，而且最先被拒绝的是 `url` 这个请求。返回重新登录的步骤。 */
async function rejectSession(page: Page, url: RegExp) {
  await page.route(url, route => route.fulfill({ status: 401, json: { detail: 'Unauthorized' } }))
  return async () => {
    await page.unroute(url)
    await page.getByPlaceholder('输入账号').fill(USER)
    await page.getByPlaceholder('输入密码').fill(PASSWORD)
    await page.getByRole('button', { name: '登录' }).click()
  }
}

for (const [name, path, url] of [['浏览', '/browse', /\/api\/movies/], ['首页', '/', /\/api\/folders/]] as const) {
  test(`登录失效后打开“${name}”：立即显示登录页，登录后回到原处`, async ({ page }) => {
    await page.goto('/favorites')
    await expect(page.getByRole('heading', { name: '我的收藏' })).toBeVisible()
    const signIn = await rejectSession(page, url)
    await page.getByRole('link', { name, exact: true }).click()
    await expect(page.getByPlaceholder('输入密码')).toBeVisible()
    await signIn()
    await expect(page.locator('.home-poster-card').first()).toBeVisible()
    expect(new URL(page.url()).pathname).toBe(path)
  })
}

test('播放中登录失效：画面不断，暂停后才显示登录页，登录后回到这部影片', async ({ page }) => {
  await page.goto('/')
  const movie = await findMovie(page, 'ABP123.mp4')
  await page.goto(`/detail/${movie.id}`)
  const video = page.locator('video.art-video')
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
  // 一开始播放就会保存进度，这个请求会被拒绝。
  const signIn = await rejectSession(page, /\/api\/progress\//)
  await video.evaluate(async (el: HTMLVideoElement) => {
    el.muted = true
    el.loop = true
    await el.play()
  })
  await expect(page.getByText('登录已过期，视频停下后需要重新登录')).toBeVisible()
  const before = await video.evaluate((el: HTMLVideoElement) => el.currentTime)
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.currentTime)).not.toBe(before)
  expect(await video.evaluate((el: HTMLVideoElement) => el.paused)).toBe(false)

  await video.evaluate((el: HTMLVideoElement) => el.pause())
  await expect(page.getByPlaceholder('输入密码')).toBeVisible()
  await signIn()
  await expect(video).toBeAttached()
  await expect(page).toHaveURL(new RegExp(`/detail/${movie.id}$`))
})
