import { expect, test, type Page } from '@playwright/test'
import { callApi, findMovie, openSettings } from './helpers'

const focusedIn = (page: Page, selector: string) =>
  expect.poll(() => page.evaluate(sel => document.activeElement?.closest(sel) !== null, selector), { message: `焦点应在 ${selector} 里` }).toBe(true)

/** 正反各按一圈多，焦点都不能出去。 */
async function tabStaysIn(page: Page, selector: string) {
  const count = await page.locator(selector).last().locator('a[href], button, input, select, textarea').count()
  for (const key of ['Tab', 'Shift+Tab']) {
    for (let i = 0; i < Math.min(count, 30) + 2; i++) {
      await page.keyboard.press(key)
      expect(await page.evaluate(sel => document.activeElement?.closest(sel) !== null, selector)).toBe(true)
    }
  }
}

test('只用键盘：设置、排序菜单、编辑窗口都能打开、操作和关闭，焦点回到原处', async ({ page }) => {
  await page.goto('/')
  const card = page.locator('.home-poster-card', { hasText: '葬送的芙莉莲' })
  const poster = card.getByRole('link')
  await expect(poster).toBeVisible()

  const settings = page.getByRole('button', { name: '设置', exact: true })
  await settings.focus()
  await page.keyboard.press('Enter')
  const drawer = '.settings-drawer-panel[role=dialog]'
  await focusedIn(page, drawer)
  await tabStaysIn(page, drawer)
  await page.keyboard.press('Escape')
  await expect(page.locator(drawer)).toHaveCount(0)
  await expect(settings).toBeFocused()

  const sort = page.getByRole('button', { name: /^排序方式/ })
  await sort.focus()
  await page.keyboard.press('Enter')
  await expect(page.getByRole('menuitemradio', { checked: true })).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(page.getByRole('menu')).toHaveCount(0)
  await expect(sort).toBeFocused()
  await page.keyboard.press('Enter')
  await page.keyboard.press('End')
  await page.keyboard.press('ArrowDown')
  await expect(page.getByRole('menuitemradio').first()).toBeFocused()
  await page.keyboard.press('Escape')

  await poster.focus()
  await page.keyboard.press('Shift+F10')
  await focusedIn(page, '[role=menu]')
  await page.getByRole('menuitem', { name: '编辑信息' }).focus()
  await page.keyboard.press('Enter')
  await expect(page.getByRole('dialog').getByLabel('标题')).toBeVisible()
  await expect(page.getByRole('dialog').getByRole('textbox', { name: '演员' })).toBeVisible()
  await tabStaysIn(page, '[role=dialog]')
  await page.keyboard.press('Escape')
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await expect(poster).toBeFocused()

  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(/\/folder\?path=/)
})

test('首页海报是链接：按住 Ctrl 在新标签页打开，右键和标记已看照旧', async ({ page, context }) => {
  await page.goto('/')
  const card = page.locator('.home-poster-card', { hasText: 'Sword Art Online' })
  const opened = context.waitForEvent('page')
  await card.click({ modifiers: ['ControlOrMeta'] })
  const tab = await opened
  await expect(tab).toHaveURL(/\/folder\?path=.*Sword/)
  await expect(tab.locator('.folder-episode-grid .media-grid-card')).toHaveCount(1)
  await tab.close()
  await expect(page).toHaveURL(/\/$/)

  await card.click({ button: 'right' })
  await expect(page.getByRole('menu')).toBeVisible()
  await page.keyboard.press('Escape')

  await card.hover()
  await card.getByRole('button', { name: '标记已看' }).click()
  await expect(card.getByRole('button', { name: '取消已看' })).toBeVisible()
  await expect(page).toHaveURL(/\/$/)
  await card.getByRole('button', { name: '取消已看' }).click()
  await expect(card.getByRole('button', { name: '标记已看' })).toBeVisible()

  await card.click()
  await expect(page).toHaveURL(/\/folder\?path=.*Sword/)
})

test('手机上长按首页海报打开菜单，点别处关闭，轻点才进入', async ({ browser, baseURL, storageState }) => {
  const context = await browser.newContext({ baseURL, storageState, hasTouch: true, isMobile: true, viewport: { width: 390, height: 844 } })
  const page = await context.newPage()
  await page.goto('/')
  const card = page.locator('.home-poster-card', { hasText: 'Sword Art Online' })
  // 桌面版 Chromium 模拟触摸时没有长按；Android 长按后发出的就是这个事件。
  await card.getByRole('link').dispatchEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 200, clientY: 300 })
  await expect(page.getByRole('menu')).toBeVisible()
  await expect(page).toHaveURL(/\/$/)
  await page.touchscreen.tap(5, 5)
  await expect(page.getByRole('menu')).toHaveCount(0)
  await card.tap()
  await expect(page).toHaveURL(/\/folder\?path=.*Sword/)
  await context.close()
})

test('影片卡片、继续观看、收藏和搜索结果都是链接：键盘能进，按住 Ctrl 在新标签页打开', async ({ page, context }) => {
  await page.goto('/')
  const movie = await findMovie(page, 'Sword Art Online')
  const detail = `/detail/${movie.id}`
  await callApi(page, `/movies/${movie.id}/tags`, { method: 'POST', body: { tag: 'favorite' } })
  await callApi(page, `/progress/${movie.id}`, { method: 'POST', body: { position: 300, duration: 1000 } })

  const places: [string, string][] = [
    ['/', '.home-continue-item'],
    [`/folder?${new URLSearchParams({ path: movie.folder_levels, media_root: movie.media_root })}`, '.folder-episode-grid'],
    ['/browse', '.browse-page .media-grid'],
    ['/favorites', '.favorites-page .media-grid'],
  ]
  for (const [url, area] of places) {
    await page.goto(url)
    const link = page.locator(`${area} a[href="${detail}"]`)
    await expect(link, url).toBeVisible()
    const opened = context.waitForEvent('page')
    await link.click({ modifiers: ['ControlOrMeta'] })
    const tab = await opened
    await expect(tab).toHaveURL(new RegExp(`${detail}$`))
    await tab.close()
    await expect(page).not.toHaveURL(/detail/)
    await link.focus()
    await page.keyboard.press('Enter')
    await expect(page, url).toHaveURL(new RegExp(`${detail}$`))
  }

  await page.goto('/favorites')
  const card = page.locator('.favorites-page .media-grid-card', { has: page.locator(`a[href="${detail}"]`) })
  await card.hover()
  await card.getByRole('button', { name: '取消收藏' }).click()
  await expect(card).toHaveCount(0)
  await expect(page).toHaveURL(/favorites/)

  await page.getByRole('button', { name: '展开搜索' }).click()
  await page.getByRole('textbox', { name: '搜索' }).fill('Sword')
  const result = page.locator(`header a[href="${detail}"]:visible`)
  await expect(result).toBeVisible()
  await result.focus()
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(new RegExp(`${detail}$`))
  await expect(result).toHaveCount(0)
})

test('弹窗里的控件都有名字', async ({ page }) => {
  await openSettingsTabs(page)
  await page.goto('/browse')
  await expect(page.locator('main input[type=checkbox], aside input[type=checkbox]').first()).toBeAttached()
  expect(await unnamed(page)).toEqual([])
})

async function openSettingsTabs(page: Page) {
  await page.goto('/')
  await openSettings(page)
  const tabs = page.getByRole('dialog', { name: '设置' }).getByRole('tab')
  for (let i = 0; i < await tabs.count(); i++) {
    await tabs.nth(i).click()
    expect(await unnamed(page), await tabs.nth(i).innerText()).toEqual([])
  }
}

const unnamed = (page: Page) => page.evaluate(() => [...document.querySelectorAll<HTMLInputElement>('button, a[href], input, select, textarea')]
  .filter(item => item.getClientRects().length > 0 && item.type !== 'hidden')
  .filter(item => !(item.getAttribute('aria-label') || item.getAttribute('aria-labelledby') || item.title || item.innerText?.trim() || item.placeholder || item.labels?.length || item.querySelector('img[alt]:not([alt=""])')))
  .map(item => item.outerHTML.slice(0, 160)))
