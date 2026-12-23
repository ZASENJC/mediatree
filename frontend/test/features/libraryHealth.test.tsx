// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { api, setActiveLibrary, type MediaRoot } from '../../sdk/api'
import { platformApi } from '../../sdk/api/platform'
import LibraryHealthPage from '../../features/health/LibraryHealth'

const movies = { path: '/media/movies', label: '电影', movie_count: 1 }
// 输过的密码会记到页面刷新，所以每条用例用新的路径。
let anime: MediaRoot
let special: MediaRoot
let nextId = 0
const locked = (label: string) => ({ path: `/media/locked-${nextId += 1}`, label, movie_count: 1, locked: true })

let root: Root
let element: HTMLElement
const checked: string[] = []

async function open(url: string, libraries: MediaRoot[]) {
  vi.spyOn(api, 'mediaRoots').mockResolvedValue({ items: libraries })
  await act(async () => root.render(createElement(MemoryRouter, { initialEntries: [url] }, createElement(LibraryHealthPage))))
}
const select = () => element.querySelector('select')!
const dialog = () => document.querySelector<HTMLFormElement>('.glass-modal form')
const change = (field: HTMLInputElement | HTMLSelectElement, value: string) => act(async () => {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), 'value')!.set!.call(field, value)
  field.dispatchEvent(new Event(field instanceof HTMLInputElement ? 'input' : 'change', { bubbles: true }))
})
const enterPassword = async (password: string) => {
  await change(dialog()!.querySelector('input')!, password)
  await act(async () => { dialog()!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
}
const cancel = () => act(async () => dialog()!.querySelector<HTMLButtonElement>('button[type=button]')!.click())

beforeEach(() => {
  checked.length = 0
  anime = locked('动画')
  special = locked('特别')
  setActiveLibrary('')
  vi.spyOn(platformApi, 'libraryHealth').mockImplementation(async mediaRoot => {
    checked.push(mediaRoot)
    return { media_root: mediaRoot, counts: { duplicates: 0, missing_episodes: 0, unscraped: 0, missing_cover: 0, pending_review: 0 } }
  })
  vi.spyOn(api, 'verifyLibrary').mockImplementation(async (_path, password) => ({ ok: password === 'right' }))
  element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
})
afterEach(async () => {
  await act(async () => root.unmount())
  element.remove()
  vi.restoreAllMocks()
})

it('选到上锁的媒体库：先输密码，取消就留在原来的库', async () => {
  await open('/library-health', [movies, anime])
  await change(select(), anime.path)
  expect(dialog()).not.toBeNull()
  expect(select().value).toBe(movies.path)
  await cancel()
  expect(dialog()).toBeNull()
  expect(checked).toEqual([movies.path])

  await change(select(), anime.path)
  await enterPassword('wrong')
  expect(checked).toEqual([movies.path])
  await enterPassword('right')
  expect(dialog()).toBeNull()
  expect(select().value).toBe(anime.path)
  expect(checked).toEqual([movies.path, anime.path])
})

it('上锁的媒体库不作为默认项；顶栏正在用的已经验证过', async () => {
  await open('/library-health', [anime, movies])
  expect(checked).toEqual([movies.path])
  await act(async () => root.render(null))

  setActiveLibrary(anime.path)
  await open('/library-health', [movies, anime])
  expect(checked).toEqual([movies.path, anime.path])
  expect(dialog()).toBeNull()
})

it('直接打开上锁媒体库的网址，全都没验证过：只显示说明', async () => {
  await open(`/library-health?media_root=${encodeURIComponent(anime.path)}`, [anime, special])
  expect(dialog()).not.toBeNull()
  await cancel()
  expect(element.textContent).toContain('输入密码后才能查看')
  expect(checked).toEqual([])

  await change(select(), special.path)
  await enterPassword('right')
  expect(checked).toEqual([special.path])
})
