import { expect, test } from '@playwright/test'
import { callApi, PASSWORD, SESSION_FILE, USER } from './helpers'

test('首次建号并配置媒体库', async ({ page }) => {
  await page.goto('/')
  const { auth_configured } = await (await page.request.get('/api/auth/status')).json()

  if (auth_configured) {
    // 对着已初始化的服务器重复跑：直接登录。
    await page.getByPlaceholder('输入账号').fill(USER)
    await page.getByPlaceholder('输入密码').fill(PASSWORD)
    await page.getByRole('button', { name: '登录' }).click()
  } else {
    await page.getByPlaceholder('创建管理员账号').fill(USER)
    await page.getByPlaceholder('至少 8 位密码').fill('short')
    await page.locator('button[type=submit]').click()
    await expect(page.getByText('密码至少需要 8 位')).toBeVisible()

    await page.getByPlaceholder('至少 8 位密码').fill(PASSWORD)
    await page.locator('button[type=submit]').click()

    await page.getByRole('button', { name: '开始配置' }).click()
    const save = page.getByRole('button', { name: /完成|保存/ })
    for (;;) {
      await page.getByRole('button', { name: /^不刮削/ }).click()
      if (await save.isVisible()) break
      await page.getByRole('button', { name: '下一步' }).click()
    }
    await save.click()
  }
  await expect(page.getByRole('button', { name: '设置', exact: true })).toBeVisible({ timeout: 60_000 })

  // 首次扫描在后台进行，等到所有影片入库。
  await expect.poll(async () => (await callApi<{ total: number }>(page, '/movies?limit=1')).total, { timeout: 60_000 })
    .toBeGreaterThan(20)
  const { items } = await callApi<{ items: { path: string }[] }>(page, '/media-roots')
  const anime = items.find(item => item.path.endsWith('/Anime'))!
  await page.evaluate(path => localStorage.setItem('mediatree_library', path), anime.path)
  await page.context().storageState({ path: SESSION_FILE })
})
