// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { request } from '../../sdk/api/client'
import { downloadFile } from '../../sdk/api/download'
import { isAbortError } from '../../sdk/api/errors'
import { setToken } from '../../sdk/api/session'

const offline = () => new TypeError('Failed to fetch')
const fetchMock = vi.fn<typeof fetch>()

beforeEach(() => {
  fetchMock.mockReset()
  vi.stubGlobal('fetch', fetchMock)
  setToken('login-secret')
})
afterEach(() => {
  setToken('')
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe('断网时重试', () => {
  beforeEach(() => { vi.useFakeTimers() })
  const settle = async (promise: Promise<unknown>) => {
    const result = promise.catch((error: unknown) => error)
    await vi.advanceTimersByTimeAsync(5000)
    return result
  }

  it('读取失败等一秒再试一次，还是不行才报错', async () => {
    fetchMock.mockRejectedValueOnce(offline()).mockResolvedValueOnce(Response.json({ ok: 1 }))
    const recovered = request('/config')
    await vi.advanceTimersByTimeAsync(900)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(await settle(recovered)).toEqual({ ok: 1 })

    fetchMock.mockReset().mockRejectedValue(offline())
    expect(await settle(request('/config'))).toBeInstanceOf(TypeError)
    expect(fetchMock).toHaveBeenCalledTimes(2)
  })

  it.each(['POST', 'PUT', 'DELETE'])('写入不重试：%s', async method => {
    fetchMock.mockRejectedValue(offline())
    expect(await settle(request('/progress/1', { method }))).toBeInstanceOf(TypeError)
    expect(fetchMock).toHaveBeenCalledTimes(1)
  })

  it('服务器有回应就不重试', async () => {
    for (const status of [401, 404, 503]) {
      fetchMock.mockReset().mockResolvedValue(new Response('{}', { status }))
      await settle(request('/config', { keepSession: true }))
      expect(fetchMock).toHaveBeenCalledTimes(1)
    }
  })

  it('已取消的请求不再发出', async () => {
    const abort = new AbortController()
    fetchMock.mockImplementation(async (_, init) => {
      init!.signal!.throwIfAborted()
      throw offline()
    })
    const pending = request('/config', { signal: abort.signal })
    abort.abort()
    expect(isAbortError(await settle(pending))).toBe(true)
  })
})

describe('下载链接', () => {
  const clicked: string[] = []
  beforeEach(() => {
    clicked.length = 0
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) { clicked.push(this.href) })
  })

  it('只带一次性令牌，不带登录令牌', async () => {
    fetchMock.mockResolvedValue(Response.json({ token: 'once', expires_at: 0 }))
    await downloadFile('/backup?backup_type=full')
    expect(clicked).toHaveLength(1)
    expect(clicked[0]).toMatch(/\/api\/backup\?backup_type=full&dl=once$/)
    expect(clicked[0]).not.toContain('login-secret')
  })

  it('旧后端没有一次性令牌：取回来另存，链接里同样没有登录令牌', async () => {
    vi.stubGlobal('URL', Object.assign(URL, { createObjectURL: () => 'blob:saved', revokeObjectURL() {} }))
    fetchMock.mockImplementation(async url => (String(url).includes('download-token')
      ? new Response('{"detail":"Not Found"}', { status: 404 })
      : new Response('data')))
    await downloadFile('/backup?backup_type=core')
    expect(clicked).toEqual(['blob:saved'])
    expect(fetchMock.mock.calls.every(([url]) => !String(url).includes('login-secret'))).toBe(true)
  })
})
