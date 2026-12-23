// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { setServerUrl } from '../../sdk/api/session'
import { flushProgress, saveProgress, startProgressOutbox } from '../../sdk/progressOutbox'

const KEY = 'mediatree:player:progress_outbox'

type Reply = { status: number; body: unknown } | 'offline'
let replies: Record<string, Reply>
let calls: Array<{ method: string; url: string; body?: unknown }>

beforeEach(() => {
  setServerUrl('')
  localStorage.clear()
  localStorage.setItem('mediatree_token', 't')
  calls = []
  replies = {
    GET: { status: 200, body: { position: 0, played: false, progress_percent: 0 } },
    POST: { status: 200, body: { ok: true } },
  }
  vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
    const method = init.method ?? 'GET'
    calls.push({ method, url, body: init.body ? JSON.parse(String(init.body)) : undefined })
    const reply = replies[method]
    if (reply === 'offline') throw new TypeError('Failed to fetch')
    return new Response(JSON.stringify(reply.body), { status: reply.status })
  })
})

afterEach(() => vi.unstubAllGlobals())

const pending = () => JSON.parse(localStorage.getItem(KEY) || '[]') as Array<{ movie_id: number; position: number }>
const unavailable: Reply = { status: 503, body: { detail: '模块暂不可用', code: 'module_unavailable', module: 'user-state' } }

describe('playback progress outbox', () => {
  it('keeps the newest failed position per movie and resends it', async () => {
    replies.POST = unavailable
    expect(await saveProgress(7, 100, 1000)).toBe(false)
    expect(await saveProgress(7, 160, 1000)).toBe(false)
    expect(await saveProgress(8, 30)).toBe(false)
    expect(pending().map(item => [item.movie_id, item.position])).toEqual([[7, 160], [8, 30]])

    replies.POST = { status: 200, body: { ok: true } }
    calls = []
    await flushProgress()
    expect(calls.filter(call => call.method === 'POST').map(call => call.url)).toEqual(['/api/progress/7', '/api/progress/8'])
    expect(localStorage.getItem(KEY)).toBeNull()
  })

  it('queues while offline and clears once a later save succeeds', async () => {
    replies.POST = 'offline'
    await saveProgress(7, 100)
    replies.POST = { status: 200, body: { ok: true } }
    expect(await saveProgress(7, 130)).toBe(true)
    expect(pending()).toEqual([])
  })

  it('does not queue what the server rejected for good', async () => {
    replies.POST = { status: 404, body: { detail: 'Not Found' } }
    expect(await saveProgress(7, 100)).toBe(true)
    expect(pending()).toEqual([])
  })

  it('does not overwrite a position another device moved past', async () => {
    replies.POST = 'offline'
    await saveProgress(7, 100)
    replies.POST = { status: 200, body: { ok: true } }
    replies.GET = { status: 200, body: { position: 500, played: false, progress_percent: 50 } }
    calls = []
    await flushProgress()
    expect(calls.map(call => call.method)).toEqual(['GET'])
    expect(pending()).toEqual([])
  })

  it('leaves entries of another server alone', async () => {
    replies.POST = 'offline'
    await saveProgress(7, 100)
    setServerUrl('http://other.example')
    calls = []
    await flushProgress()
    expect(calls).toEqual([])
    expect(pending()).toHaveLength(1)
  })

  it('retries when the network returns and stops cleanly', async () => {
    replies.POST = 'offline'
    await saveProgress(7, 100)
    replies.POST = { status: 200, body: { ok: true } }
    replies.GET = 'offline'
    const stop = startProgressOutbox()
    // 读取断网时自己会再试一次，两次都失败才轮到“恢复联网”这个信号。
    await vi.waitFor(() => expect(calls.filter(call => call.method === 'GET')).toHaveLength(2), 5000)
    replies.GET = { status: 200, body: { position: 0, played: false, progress_percent: 0 } }
    await new Promise(resolve => setTimeout(resolve, 0))
    window.dispatchEvent(new Event('online'))
    await vi.waitFor(() => expect(pending()).toEqual([]))
    stop()
  })
})
