import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { request } from '../../sdk/api/client'
import { cacheGeneration, clearCache, getCached, setCache } from '../../sdk/cache'
import { createFeatureContext } from '../../sdk/context/createFeatureContext'
import type { ApiClient } from '../../sdk/context/types'
import { createMemoryStorage } from './helpers'

/** 服务器上的标题；写请求把它改成“新”。 */
let title: string
let reads: number
let hold: Promise<void> | null
let api: ApiClient

/** 收到请求时就定下内容，之后才返回。 */
const server = async (_input: RequestInfo | URL, init?: RequestInit) => {
  if (init?.method && init.method !== 'GET') {
    if (!String(_input).includes('/search')) title = '新'
    return new Response('{"ok":true}')
  }
  reads += 1
  const body = JSON.stringify({ title })
  await hold
  return new Response(body)
}

beforeEach(() => {
  title = '旧'
  reads = 0
  hold = null
  clearCache()
  vi.stubGlobal('fetch', server)
  api = createFeatureContext({
    featureId: 'home',
    storage: { localStorage: createMemoryStorage(), sessionStorage: createMemoryStorage() },
    fetchImpl: server as typeof fetch,
    apiBase: () => 'https://s1/api',
  }).api
})
afterEach(() => vi.unstubAllGlobals())

type Read = () => Promise<{ title: string }>
const feature: Read = () => api.get('/folders')
const page: Read = () => request('/folders', {}, 'folders_')

describe.each([
  ['功能包写数据，共用页面', () => api.put('/folder/edit', {}), page],
  ['共用页面写数据，功能包', () => request('/movies/1', { method: 'PUT' }), feature],
  ['功能包写数据，它自己', () => api.put('/folder/edit', {}), feature],
])('%s的缓存', (_name, write, read) => {
  it('写之前有效，写完就失效', async () => {
    await read()
    await read()
    expect(reads).toBe(1)
    await write()
    expect(await read()).toEqual({ title: '新' })
  })

  it('写之前发出的读请求不能把旧数据写回来，写之后的也不会等它', async () => {
    let release = () => {}
    hold = new Promise(resolve => { release = resolve })
    const early = read()
    await vi.waitFor(() => expect(reads).toBe(1))
    await write()
    hold = null
    expect(await read()).toEqual({ title: '新' })
    release()
    expect(await early).toEqual({ title: '旧' })
    expect(await read()).toEqual({ title: '新' })
    expect(reads).toBe(2)
  })
})

it('页面自己存的数据同样不能在清缓存之后写回来', () => {
  const since = cacheGeneration()
  api.clear()
  setCache('movies_folder_甲', '旧', since)
  expect(getCached('movies_folder_甲')).toBeNull()
})

it('搜索这类不改数据的请求保留缓存；写失败也要清', async () => {
  await Promise.all([page(), feature()])
  await api.post('/search-scrape', {}, { keepCache: true })
  await request('/search-scrape', { method: 'POST', keepCache: true })
  await Promise.all([page(), feature()])
  expect(reads).toBe(2)

  vi.stubGlobal('fetch', async () => new Response('{}', { status: 500 }))
  await expect(request('/movies/1', { method: 'DELETE' })).rejects.toThrow()
  vi.stubGlobal('fetch', server)
  await Promise.all([page(), feature()])
  expect(reads).toBe(4)
})
