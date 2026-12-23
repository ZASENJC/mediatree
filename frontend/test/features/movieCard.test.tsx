// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { expect, it, vi } from 'vitest'
import { MovieCard } from '../../components/MovieCard'
import { api, type Movie } from '../../sdk/api'

it('标记已看后马上再点一次，就是取消已看', async () => {
  const add = vi.spyOn(api, 'addTag').mockResolvedValue({})
  const remove = vi.spyOn(api, 'removeTag').mockResolvedValue({})
  const element = document.body.appendChild(document.createElement('div'))
  const root = createRoot(element)
  const movie = { id: 1, title: 'A', path: '/a.mp4', tags: [] } as unknown as Movie
  await act(async () => root.render(createElement(MovieCard, { movie, onOpen: () => {} })))
  await act(async () => {
    element.querySelector('.media-grid-card')!.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }))
  })
  const click = (title: string) => act(async () => element.querySelector<HTMLButtonElement>(`button[title="${title}"]`)!.click())
  await click('标记已看')
  await click('取消已看')
  expect(add).toHaveBeenCalledTimes(1)
  expect(remove).toHaveBeenCalledExactlyOnceWith(1, 'watched')
  expect(element.querySelector('button[title="标记已看"]')).not.toBeNull()
  await act(async () => root.unmount())
})
