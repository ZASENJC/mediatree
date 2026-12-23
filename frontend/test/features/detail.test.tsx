// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { MemoryRouter, Route, Routes } from 'react-router-dom'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import Detail from '../../features/detail/Detail'
import { api, type Movie } from '../../sdk/api'
import * as toast from '../../shell/toast'

vi.mock('../../features/player/VideoPlayer', () => ({ default: () => null }))

let root: Root
let element: HTMLElement
beforeEach(async () => {
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
  vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 404 })))
  const movie = { id: 7, code: 'A-1', title: '甲', path: '/media/甲.mkv', media_root: '', folder_levels: '', tags: ['wanted'] }
  vi.spyOn(api, 'detail').mockResolvedValue(movie as unknown as Movie)
  element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
  await act(async () => root.render(createElement(MemoryRouter, { initialEntries: ['/detail/7'] },
    createElement(Routes, null, createElement(Route, { path: '/detail/:id', element: createElement(Detail) })))))
})
afterEach(async () => {
  await act(async () => root.unmount())
  element.remove()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

const button = (label: string) => [...element.querySelectorAll('button')].find(item => item.textContent?.trim() === label)

it('收藏和取消收藏：保存成功才变，失败时说明原因', async () => {
  const add = vi.spyOn(api, 'addTag').mockResolvedValue({ ok: true })
  const remove = vi.spyOn(api, 'removeTag').mockRejectedValueOnce(new Error('存不进去')).mockResolvedValue({ ok: true })
  const shown = vi.spyOn(toast, 'showToast').mockReturnValue(undefined as never)

  await act(async () => button('收藏')!.click())
  expect(add).toHaveBeenCalledExactlyOnceWith(7, 'favorite')
  await act(async () => button('已收藏')!.click())
  expect(shown).toHaveBeenCalledExactlyOnceWith('存不进去')
  expect(button('已收藏')).toBeDefined()
  await act(async () => button('已收藏')!.click())
  expect(button('收藏')).toBeDefined()
  expect(remove).toHaveBeenLastCalledWith(7, 'favorite')
})
