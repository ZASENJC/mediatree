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

it('备用封面和刮削结果是按钮，点了就应用', async () => {
  const change = vi.spyOn(api, 'changeCover').mockResolvedValue({} as never)
  const scrape = vi.spyOn(api, 'manualScrapeMovie').mockResolvedValue({} as never)
  vi.spyOn(api, 'getAlternativeCovers').mockResolvedValue({ covers: [{ url: '/c.jpg', source: 'tmdb' }] })
  vi.spyOn(api, 'getConfig').mockResolvedValue({ tmdb_configured: true } as never)
  vi.spyOn(api, 'searchScrape').mockResolvedValue({ results: [{ title: '结果', source: 'tmdb', source_id: '7', media_type: 'movie' }] } as never)
  const element = document.body.appendChild(document.createElement('div'))
  const root = createRoot(element)
  const movie = { id: 1, title: 'A', path: '/a.mp4', tags: [] } as unknown as Movie
  await act(async () => root.render(createElement(MovieCard, { movie, onOpen: () => {} })))
  const button = (text: string) => [...document.querySelectorAll('button')].find(item => item.textContent?.includes(text))!
  const click = (text: string) => act(async () => button(text).click())
  const choose = async (item: string) => {
    await act(async () => { element.querySelector('a')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })) })
    await click(item)
  }
  await choose('更换封面')
  await click('tmdb')
  expect(change).toHaveBeenCalledWith(1, '/c.jpg')

  await choose('手动刮削')
  const input = document.querySelector<HTMLInputElement>('[role=dialog] input')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'A')
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await act(async () => [...document.querySelectorAll('button')].find(item => item.textContent === '搜索')!.click())
  await click('结果')
  expect(scrape.mock.calls[0].slice(0, 3)).toEqual([1, '结果', '7'])
  await act(async () => root.unmount())
})
