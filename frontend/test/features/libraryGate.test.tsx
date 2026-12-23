// @vitest-environment jsdom
import { act, createElement, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { LibraryGate } from '../../components/LibraryGate'
import { api, setActiveLibrary } from '../../sdk/api'

const anime = { path: '/media/anime', label: '动画', movie_count: 1, locked: true }
const special = { path: '/media/special', label: '特别', movie_count: 1, locked: true }
const movies = { path: '/media/movies', label: '电影', movie_count: 1 }

let root: Root
let element: HTMLElement
beforeEach(() => {
  setActiveLibrary('')
  vi.spyOn(api, 'mediaRoots').mockResolvedValue({ items: [movies, anime, special] })
  vi.spyOn(api, 'verifyLibrary').mockResolvedValue({ ok: true })
  element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
})
afterEach(async () => {
  await act(async () => root.unmount())
  element.remove()
  vi.restoreAllMocks()
})

const onCancel = vi.fn()
const show = (mediaRoot: string, children: ReactNode = '片名') =>
  act(async () => root.render(createElement(LibraryGate, { key: mediaRoot, mediaRoot, onCancel, children })))
const form = () => document.querySelector('.glass-modal form')

it('上锁而且没输过密码的媒体库：先要密码，取消就离开', async () => {
  await show(anime.path)
  expect(element.textContent).not.toContain('片名')
  await act(async () => form()!.querySelector<HTMLButtonElement>('button[type=button]')!.click())
  expect(onCancel).toHaveBeenCalledOnce()

  const input = form()!.querySelector('input')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'right')
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await act(async () => { form()!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
  expect(element.textContent).toContain('片名')

  // 输过一次，离开再回来不用重输。
  await show(movies.path)
  await show(anime.path)
  expect(form()).toBeNull()
})

it('没上锁的、正在使用的、没有写明的媒体库直接显示', async () => {
  setActiveLibrary(special.path)
  for (const mediaRoot of [movies.path, special.path, '']) {
    await show(mediaRoot)
    expect(form()).toBeNull()
    expect(element.textContent).toBe('片名')
  }
})
