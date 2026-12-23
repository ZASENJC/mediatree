// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { unstable_HistoryRouter as HistoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { clearCache, setActiveLibrary, setToken } from '../../sdk/api'
import App from '../../shell/App'
import { createShell } from '../../shell/modules/shell'

vi.setConfig({ testTimeout: 30_000 })

const requests: string[] = []
let root: Root
beforeEach(() => {
  requests.length = 0
  clearCache()
  setToken('t')
  setActiveLibrary('')
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} })
})
afterEach(async () => {
  await act(async () => root.unmount())
  setToken('')
  vi.unstubAllGlobals()
})

async function open(locked: boolean) {
  const items = [{ path: '/media/movies', label: '电影', movie_count: 1 }, { path: '/media/anime', label: '动画', movie_count: 1, locked }]
  const answers: Record<string, unknown> = {
    '/api/media-roots': { items },
    '/api/setup/status': { needs_setup: false, roots: [] },
    '/api/media-token': { token: 'm', expires_at: Date.now() / 1000 + 3600 },
  }
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    const path = String(url).split('?')[0]
    requests.push(path)
    return path in answers ? Response.json(answers[path]) : Response.json({ detail: 'Not Found' }, { status: 404 })
  }))
  const shell = createShell()
  const element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
  await act(async () => root.render(createElement(HistoryRouter, { history: shell.history as never }, createElement(App, { shell }))))
  await settle(() => document.body.textContent!.includes('选择要浏览的媒体库'))
}
const tick = (ms: number) => act(async () => { await new Promise(resolve => setTimeout(resolve, ms)) })
/** 页面脚本是动态加载的，机器忙时要等一会儿。 */
async function settle(done: () => boolean) {
  for (let i = 0; i < 300 && !done(); i++) await tick(50)
  expect(done()).toBe(true)
}
const button = (label: string) => [...document.querySelectorAll('button')].find(item => item.textContent === label)

it('有上锁的媒体库而且还没选过：必须选一个，之前不取任何内容', async () => {
  await open(true)
  expect(button('取消')).toBeUndefined()
  await tick(300)
  expect(requests).not.toContain('/api/folders')

  // 忘了密码还能进设置重设；关掉设置又回到选库窗口。
  await act(async () => button('忘记密码？到设置里重设')!.click())
  expect(document.body.textContent).not.toContain('选择要浏览的媒体库')
  await settle(() => document.querySelector('[aria-label="关闭设置"]') !== null)
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="关闭设置"]')!.click())
  await settle(() => document.body.textContent!.includes('选择要浏览的媒体库'))
  expect(requests).not.toContain('/api/folders')
})

it('没有上锁的媒体库：可以取消，照常显示', async () => {
  await open(false)
  expect(button('取消')).toBeDefined()
  await settle(() => requests.includes('/api/folders'))
})
