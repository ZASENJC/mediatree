import { expect, type Page } from '@playwright/test'

export const SESSION_FILE = 'e2e/test-results/session.json'
export const USER = process.env.E2E_USER ?? 'admin'
export const PASSWORD = process.env.E2E_PASSWORD ?? 'e2e-password'

/** 用页面里已登录的会话直接问后端，用来准备数据和核对结果。 */
export function callApi<T>(page: Page, path: string, init: { method?: string; body?: unknown } = {}): Promise<T> {
  return page.evaluate(async ({ path, method, body }) => {
    const res = await fetch(`/api${path}`, {
      method,
      headers: {
        Authorization: `Bearer ${localStorage.getItem('mediatree_token')}`,
        ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    if (!res.ok) throw new Error(`${method ?? 'GET'} ${path} → ${res.status}`)
    return res.json()
  }, { path, method: init.method, body: init.body })
}

export interface MovieRow { id: number; code: string; path: string; folder_levels: string; media_root: string }

export async function findMovie(page: Page, pathPart: string): Promise<MovieRow> {
  const { movies } = await callApi<{ movies: MovieRow[] }>(page, '/movies?limit=500')
  const movie = movies.find(item => item.path.includes(pathPart))
  expect(movie, `测试媒体里应有 ${pathPart}`).toBeTruthy()
  return movie!
}

/** 后端是否提供这个新接口；旧后端返回 404 / 401 / 405。 */
export async function supports(page: Page, path: string): Promise<boolean> {
  return page.evaluate(async path => {
    const res = await fetch(`/api${path}`, { headers: { Authorization: `Bearer ${localStorage.getItem('mediatree_token')}` } })
    const ok = res.ok
    await res.body?.cancel()
    return ok
  }, path)
}

/** 样本视频只有 2 秒，路过播放页就会看完，旧后端上又改不回未看。只是路过的用例不把进度写进后端。 */
export async function keepUnwatched(page: Page) {
  await page.route(/\/api\/(progress\/\d+|movies\/\d+\/tags)$/, route => {
    const request = route.request()
    const watching = request.method() === 'POST' && (request.url().includes('/progress/') || request.postDataJSON().tag === 'watched')
    return watching ? route.fulfill({ json: { ok: true, played: false, progress_percent: 0 } }) : route.continue()
  })
}

export async function openSettings(page: Page, tab?: string) {
  await page.getByRole('button', { name: '设置', exact: true }).click()
  await expect(page.getByRole('dialog', { name: '设置' })).toBeVisible()
  if (tab) await page.getByRole('tab', { name: tab }).click()
}

/**
 * 在播放器设置里选转码方式。菜单展开时有动画，没点中的话 Playwright 会滚动页面，
 * 鼠标离开播放器后菜单就收起了，所以没选上时整段重来。
 */
export async function chooseTranscode(page: Page, mode: string) {
  await expect(async () => {
    const entry = page.locator('[data-name=setting_transcode]:visible')
    const choice = page.locator('.art-setting-item:visible').getByText(mode, { exact: true })
    await page.locator('.art-video-player').hover({ timeout: 15_000 })
    // 菜单收起后再打开，停在上次看的那一层。
    if (!(await entry.count()) && !(await choice.count())) await page.locator('.art-control-setting').click({ timeout: 15_000 })
    if (!(await choice.count())) await entry.click({ timeout: 15_000 })
    await choice.click({ timeout: 15_000 })
  }).toPass({ timeout: 90_000 })
}
