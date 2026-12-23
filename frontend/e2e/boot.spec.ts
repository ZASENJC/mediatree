import { expect, test, type Page, type Route } from '@playwright/test'

const settingsButton = (page: Page) => page.getByRole('button', { name: '设置', exact: true })
const unavailable = (route: Route) => route.fulfill({ status: 503 })

/** 入口脚本和样式的地址。 */
async function entries(page: Page) {
  const html = await (await page.request.get('/')).text()
  return {
    html,
    script: /<script type="module"[^>]* src="([^"]+)"/.exec(html)![1],
    style: /<link rel="stylesheet"[^>]* href="([^"]+)"/.exec(html)![1],
  }
}

function countPageLoads(page: Page) {
  let count = 0
  page.on('request', request => { if (request.isNavigationRequest()) count += 1 })
  return () => count
}

for (const kind of ['script', 'style'] as const) {
  test(`入口${kind === 'script' ? '脚本' : '样式'}暂时取不到：自动重试后正常显示`, async ({ page }) => {
    let failures = 2
    await page.route(`**${(await entries(page))[kind]}`, route => (failures-- > 0 ? unavailable(route) : route.continue()))
    await page.goto('/favorites')
    await expect(page.getByRole('heading', { name: '我的收藏' })).toBeVisible()
    await expect(page.getByRole('button', { name: '重新加载' })).toHaveCount(0)
  })
}

test('入口脚本一直取不到：显示说明，恢复后点“重新加载”就好', async ({ page }) => {
  const { script } = await entries(page)
  await page.route(`**${script}`, unavailable)
  await page.goto('/')
  await expect(page.getByRole('alert')).toContainText('页面没有加载完整')
  await page.unroute(`**${script}`)
  await page.getByRole('button', { name: '重新加载' }).click()
  await expect(settingsButton(page)).toBeVisible()
})

test('入口脚本取得到但运行不了：最多自动刷新两次，不会一直刷新', async ({ page }) => {
  const { script } = await entries(page)
  await page.route(`**${script}`, route => (route.request().resourceType() === 'script' ? unavailable(route) : route.continue()))
  const loads = countPageLoads(page)
  await page.goto('/')
  await expect(page.getByRole('alert')).toContainText('页面没有加载完整')
  expect(loads()).toBe(3)
})

test.describe('页面脚本', () => {
  /** 除入口外的脚本都按 `answer` 处理，直到调用返回的函数。 */
  async function blockPages(page: Page, answer: (route: Route) => unknown) {
    const { script } = await entries(page)
    const others = (url: URL) => /^\/assets\/.*\.js$/.test(url.pathname) && url.pathname !== script
    await page.route(others, answer)
    return () => page.unroute(others)
  }

  test('暂时取不到：自动再取一次', async ({ page }) => {
    const seen = new Set<string>()
    await blockPages(page, route => {
      const url = route.request().url()
      if (seen.has(url)) return route.continue()
      seen.add(url)
      return unavailable(route)
    })
    const loads = countPageLoads(page)
    await page.goto('/favorites')
    await expect(page.getByRole('heading', { name: '我的收藏' })).toBeVisible()
    expect(loads()).toBe(1)
  })

  test('一直取不到：只在那一块显示说明，恢复后点“重新加载”就好', async ({ page }) => {
    const unblock = await blockPages(page, unavailable)
    await page.goto('/favorites')
    await expect(page.getByRole('alert')).toContainText('页面没有加载出来')
    await expect(settingsButton(page)).toBeVisible()
    await unblock()
    await page.getByRole('button', { name: '重新加载' }).click()
    await expect(page.getByRole('heading', { name: '我的收藏' })).toBeVisible()
  })

  test('服务器已更新、旧脚本不存在：刷新一次；还是不行就停下来提示', async ({ page }) => {
    const { html, script } = await entries(page)
    await blockPages(page, route => route.fulfill({ status: 404 }))
    await page.route(url => url.pathname === '/', route =>
      route.fulfill({ contentType: 'text/html', body: html.replace(script, '/assets/index-newer.js') }))
    const loads = countPageLoads(page)
    await page.goto('/favorites')
    await expect.poll(loads).toBe(2)
    await expect(page.getByRole('alert')).toContainText('页面没有加载出来')
    await page.waitForTimeout(5000)
    expect(loads()).toBe(2)
  })
})
