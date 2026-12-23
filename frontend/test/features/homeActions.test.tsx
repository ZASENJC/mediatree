// @vitest-environment jsdom
import { act } from 'react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { createHomeFeature } from '../../features/home'
import { createFeatureContext } from '../../sdk/context/createFeatureContext'
import { createMutableSession } from '../../sdk/context/session'
import type { FeatureContext } from '../../sdk/context/types'
import { createMemoryStorage } from '../sdk/helpers'

const folder = { name: '甲', path: '甲', media_root: '/media', is_leaf: true, movie_count: 2, special_count: 2, cover: 'https://img/old.jpg' }
const movie = { id: 5, path: '/media/甲/1.mkv', code: 'A-1', title: '第一集', tmdb_type: 'tv', tmdb_season: 1, tmdb_episode: 3, episode_title: '出发' }
const found = { source_id: '9', source: 'tmdb', media_type: 'tv', title: '甲（正式名）', year: '2020' }

const BODIES: Array<[string, unknown]> = [
  ['/folders', { tree: [folder] }],
  ['/recent-watched', { movies: [movie], total: 1 }],
  ['/loose-movies', { movies: [], total: 0 }],
  ['/config', { tmdb_configured: true }],
  ['/library-settings', []],
  ['/search-scrape', { results: [found] }],
  ['/search-backdrops', { backdrops: [{ ...found, backdrop_url: 'https://img/bd.jpg' }] }],
  ['/alternative-covers', { covers: [{ url: 'https://img/new.jpg', source: 'tmdb' }] }],
  ['/apply-folder-scrape', { ok: true, title: '甲（正式名）' }],
  ['/movies', { movies: [movie], total: 1 }],
]

let element: HTMLElement
let ctx: FeatureContext
let home: ReturnType<typeof createHomeFeature>
/** 会改数据的请求：`POST /folder/cover {...}`。 */
let writes: string[]
let failing: string

const settle = () => act(async () => { for (let i = 0; i < 5; i += 1) await new Promise(resolve => setTimeout(resolve, 0)) })

beforeEach(async () => {
  writes = []
  failing = ''
  const fetchImpl = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input).replace('https://s1/api', '')
    if (init?.method && init.method !== 'GET') writes.push(`${init.method} ${path} ${init.body}`)
    const failed = failing !== '' && path.startsWith(failing)
    const body = failed ? { detail: '目录只读' } : BODIES.find(([part]) => path.includes(part))?.[1] ?? { ok: true, items: [] }
    return new Response(JSON.stringify(body), { status: failed ? 500 : 200, headers: { 'Content-Type': 'application/json' } })
  }) as typeof fetch
  ctx = createFeatureContext({
    featureId: 'home',
    contractVersion: '1.0.0',
    session: createMutableSession({ token: 't', activeLibrary: '/media', serverUrl: 'https://s1' }),
    storage: { localStorage: createMemoryStorage(), sessionStorage: createMemoryStorage() },
    fetchImpl,
    apiBase: () => 'https://s1/api',
    navigation: { navigate() {}, current: () => ({ pathname: '/', search: '', state: null }), subscribe: () => () => {} },
  })
  vi.spyOn(ctx.ui, 'toast').mockReturnValue()
  vi.spyOn(ctx, 'navigate')
  element = document.body.appendChild(document.createElement('div'))
  home = createHomeFeature('1.1.01')
  await act(async () => { await home.mount(element, ctx, { params: {}, search: '' }) })
  await settle()
})
afterEach(async () => {
  await act(async () => { await home.dispose() })
  document.body.innerHTML = ''
  vi.restoreAllMocks()
})

const click = async (target: Element) => {
  await act(async () => { target.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true })) })
  await settle()
}
const byText = (selector: string, text: string) =>
  [...document.querySelectorAll(selector)].find(node => node.textContent?.trim() === text)!
const choose = async (item: string) => {
  await act(async () => { element.querySelector('.home-poster-card')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })) })
  await settle()
  await click(byText('[role=menuitem]', item))
}
const dialog = () => document.querySelector('.glass-modal')
const toasts = () => vi.mocked(ctx.ui.toast).mock.calls.map(([message]) => message)
const target = '"folder":"甲","media_root":"/media"'

it('继续观看在上、文件夹在下，点开进详情页', async () => {
  const item = element.querySelector('.home-continue-item')!
  expect(item.textContent).toContain('S1:E3 - 出发')
  const [divider, grid] = ['.home-section-separator', '.home-poster-grid'].map(name => element.querySelector(name)!)
  expect(item.compareDocumentPosition(divider)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
  expect(divider.compareDocumentPosition(grid)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
  await click(item.querySelector('a[href="/detail/5"]')!)
  expect(ctx.navigate).toHaveBeenCalledWith('/detail/5')
})

it('标记已看，服务器拒绝时恢复原样并说明原因', async () => {
  const button = () => element.querySelector('.home-poster-watched-action')!
  await click(button())
  expect(writes).toEqual([`POST /folder/watched {${target},"watched":true}`])
  expect(button().getAttribute('title')).toBe('取消已看')
  failing = '/folder/watched'
  await click(button())
  expect(button().getAttribute('title')).toBe('取消已看')
  expect(toasts()).toEqual(['目录只读'])
})

it('手动刮削：默认搜目录名，可以应用结果或只换背景', async () => {
  await choose('手动刮削')
  expect(dialog()!.textContent).toContain('手动刮削目录: 甲')
  await click(byText('button', '搜索'))
  expect(writes[0]).toBe('POST /search-scrape {"query":"甲","scraper":"auto","media_root":"/media"}')
  await click(byText('a', '选背景'))
  expect(writes[writes.length - 1]).toBe(`POST /folder/backdrop {${target},"url":"https://img/bd.jpg"}`)
  expect(dialog()).not.toBeNull()
  await click(byText('a', '应用'))
  expect(writes[writes.length - 1]).toBe(`POST /apply-folder-scrape {${target},"source_id":"9","source":"tmdb","media_type":"tv"}`)
  expect(dialog()).toBeNull()
  expect(toasts()).toEqual(['背景图已更新', '已应用: 甲（正式名）'])
})

it('更换封面后图片换一个地址重新加载', async () => {
  await choose('更换封面')
  await click(dialog()!.querySelector('img[src="https://img/new.jpg"]')!)
  expect(writes[writes.length - 1]).toBe(`POST /folder/cover {${target},"url":"https://img/new.jpg"}`)
  expect(dialog()).toBeNull()
  expect(element.querySelector('.home-poster-cover img')!.getAttribute('src')).toBe('https://img/old.jpg?v=1')
})

it('编辑信息：填的是第一部影片，保存失败时留在窗口里', async () => {
  await choose('编辑信息')
  expect(dialog()!.querySelector('input')!.value).toBe('第一集')
  const submit = async () => {
    await act(async () => { dialog()!.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
    await settle()
  }
  failing = '/folder/edit'
  await submit()
  expect(dialog()!.textContent).toContain('目录只读')
  failing = ''
  await submit()
  expect(writes[1]).toBe(`PUT /folder/edit {${target},"fields":{"title":"第一集","code":"A-1"}}`)
  expect(dialog()).toBeNull()
})

it('重新刮削、显示花絮、删除', async () => {
  await choose('重新刮削')
  await choose('显示花絮 (2)')
  const ask = vi.spyOn(ctx.ui, 'confirm').mockResolvedValueOnce(false).mockResolvedValueOnce(true)
  await choose('删除')
  await choose('删除')
  expect(ask).toHaveBeenCalledWith('确定要删除目录 "甲" 下的所有影片？\n此操作不可撤销。')
  expect(writes).toEqual([
    `POST /rescrape-folder {${target}}`,
    `POST /folder/specials {${target},"show_specials":true}`,
    `POST /folder/delete {${target}}`,
  ])
  expect(toasts()).toEqual(['刮削任务已触发', '已显示花絮', '已删除'])
})
