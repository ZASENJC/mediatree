import { readFileSync } from 'node:fs'
import { expect, test } from '@playwright/test'
import { findMovie, keepUnwatched, openSettings, supports } from './helpers'

const font = readFileSync(new URL('../../rust/modules/subtitles/tests/fixtures/chinese.ttf', import.meta.url))
const file = (name: string, buffer: Buffer) => ({ name, mimeType: 'application/octet-stream', buffer })

test('播放页开着时上传字体，不用刷新就会用上；可以删除', async ({ page }) => {
  await keepUnwatched(page)
  await page.goto('/')
  await page.goto(`/detail/${(await findMovie(page, '单视频目录')).id}`)
  await expect(page.locator('.artplayer-plugin-ass')).toBeAttached({ timeout: 60_000 })

  await openSettings(page)
  const panel = page.locator('.settings-section').filter({ has: page.getByRole('heading', { name: '字幕字体' }) })
  const rows = panel.getByRole('listitem').filter({ has: page.getByRole('button') })
  await expect(panel).toContainText('还没有上传字体')
  const used = page.waitForResponse(res => /\/api\/subtitle-fonts\/[^/]+\.ttf\?v=436$/.test(res.url()))
  await panel.locator('input').setInputFiles(file('e2e.ttf', font))
  await expect(panel.getByRole('status')).toContainText('已上传')
  await expect(rows).toHaveCount(1)
  expect((await used).status()).toBe(200)

  page.on('dialog', dialog => dialog.accept())
  await rows.getByRole('button').click()
  await expect(panel.getByRole('status')).toContainText('已删除')
  await expect(rows).toHaveCount(0)
})

test('不是字体的文件：写明原因，不会留下', async ({ page }) => {
  await page.goto('/')
  test.skip(!(await supports(page, '/backups')), '旧后端不检查文件内容')
  await openSettings(page)
  const panel = page.locator('.settings-section').filter({ has: page.getByRole('heading', { name: '字幕字体' }) })
  await panel.locator('input').setInputFiles(file('fake.ttf', Buffer.from('not a font')))
  await expect(panel.getByRole('status')).toHaveText('上传失败：文件内容不是有效的字体')
  await expect(panel).toContainText('还没有上传字体')
})
