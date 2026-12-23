import { expect, test, type Locator, type Page } from '@playwright/test'
import { findMovie } from './helpers'

const TOO_LARGE = '字幕超过 128 MB，无法在网页中显示，请用外部播放器观看'
const FAILED = '字幕加载失败，文件可能已被移动或无法转换'

async function openPlayer(page: Page, pathPart: string): Promise<Locator> {
  await page.goto('/')
  await page.goto(`/detail/${(await findMovie(page, pathPart)).id}`)
  const video = page.locator('video.art-video')
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
  return video
}

/** 让匹配的字幕请求失败；`detail` 为空时与旧后端一样不说原因。 */
const failSubtitle = (page: Page, url: RegExp, status: number, detail?: string) =>
  page.route(url, route => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify({ detail: detail ?? 'Not Found' }) }))

const openSubtitleMenu = async (page: Page) => {
  await page.locator('.art-video-player').hover()
  await page.locator('.art-control-setting').click()
  await page.locator('.art-settings').getByText('字幕', { exact: true }).click()
}
const failure = (page: Page) => page.locator('.mediatree-player-frame').getByRole('alert')
const chosen = (page: Page) => page.locator('.art-setting-item.art-current:visible')

test('换到加载不了的字幕：说明原因，原来的字幕和菜单都不变', async ({ page }) => {
  const video = await openPlayer(page, 'S01E02.mkv')
  await openSubtitleMenu(page)
  await expect(chosen(page)).toHaveText(/chs\.srt/)
  await failSubtitle(page, /\/api\/subtitle\/\d+\/1001/, 413, TOO_LARGE)
  await page.locator('.art-settings').getByText(/cht\.srt/).click()

  await expect(failure(page)).toHaveText(TOO_LARGE)
  // 选完后菜单回到第一层，那里写着当前字幕。
  const entry = page.locator('[data-name=setting_subtitle]:visible')
  await expect(entry).toHaveText(/chs\.srt/)
  await entry.click()
  await expect(chosen(page)).toHaveText(/chs\.srt/)
  const cues = () => video.evaluate((el: HTMLVideoElement) => el.textTracks[0].cues?.length ?? 0)
  expect(await cues()).toBeGreaterThan(0)
  expect(await video.evaluate((el: HTMLVideoElement) => el.error)).toBeNull()
})

test('默认的 ASS 字幕加载不了：没有说明时用固定说法，菜单回到“无字幕”', async ({ page }) => {
  await failSubtitle(page, /\/api\/subtitle\/\d+\/\d+/, 404)
  const video = await openPlayer(page, '单视频目录')
  await expect(failure(page)).toHaveText(FAILED)
  await openSubtitleMenu(page)
  await expect(chosen(page)).toHaveText(/无字幕/)
  expect(await video.evaluate((el: HTMLVideoElement) => el.error)).toBeNull()

  // 恢复后重新选就能显示。
  await page.unroute(/\/api\/subtitle\/\d+\/\d+/)
  await page.locator('.art-settings').getByText(/\.ass/).click()
  await expect(page.locator('.artplayer-plugin-ass')).toBeAttached()
  await expect(failure(page)).toHaveCount(0)
})

test('从中间开始转码时字幕跟着调整时间；加载不了时同样说明原因', async ({ page }) => {
  const video = await openPlayer(page, 'S01E02.mkv')
  await video.evaluate(async (el: HTMLVideoElement) => {
    el.pause()
    el.currentTime = 1
    await new Promise(resolve => el.addEventListener('seeked', resolve, { once: true }))
  })
  const transcode = async (mode: string) => {
    await page.locator('.art-video-player').hover()
    const entry = page.locator('[data-name=setting_transcode]:visible')
    if (!(await entry.count())) await page.locator('.art-control-setting').click()
    await entry.click()
    await page.locator('.art-setting-item:visible').getByText(mode).click()
  }
  await transcode('完整转码')
  await expect(video).toHaveAttribute('src', /start=1\.0/)
  // 原来的 0.1、2、3.1 秒。
  const starts = () => video.evaluate((el: HTMLVideoElement) => Array.from(el.textTracks[0]?.cues ?? [], cue => Math.round(cue.startTime * 10) / 10))
  await expect.poll(starts).toEqual([0, 1, 2.1])

  await failSubtitle(page, /\/api\/subtitle\/\d+\/\d+/, 503, '正在处理的字幕过多，请稍后再试')
  await transcode('音频转码')
  await expect(failure(page)).toHaveText('正在处理的字幕过多，请稍后再试')
  await page.locator('[data-name=setting_subtitle]:visible').click()
  await expect(chosen(page)).toHaveText(/无字幕/)
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 60_000 }).toBeGreaterThan(1)
})
