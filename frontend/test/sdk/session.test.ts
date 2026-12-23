import { afterEach, describe, expect, it, vi } from 'vitest'
import { request, requestRaw } from '../../sdk/api/client'
import { getToken, onSessionExpired, registerSessionResetHandler, renewingSession, setToken } from '../../sdk/api/session'

const rejected = () => vi.stubGlobal('fetch', vi.fn(async () => new Response('{"detail":"Unauthorized"}', { status: 401 })))

const expired = vi.fn()
onSessionExpired(expired)

afterEach(() => {
  setToken('')
  expired.mockClear()
})

describe('收到 401', () => {
  it('当前会话被拒绝：报告会话失效', async () => {
    rejected()
    setToken('current')
    await expect(request('/tasks')).rejects.toThrow()
    await expect(requestRaw('/subtitle-content/1/0')).rejects.toThrow()
    expect(expired.mock.calls).toEqual([['current'], ['current']])
  })

  it('登录和核对密码时的 401、没登录时的 401 都不算', async () => {
    rejected()
    await expect(request('/tasks')).rejects.toThrow()
    setToken('current')
    await expect(request('/auth/login', { method: 'POST', keepSession: true })).rejects.toThrow()
    expect(expired).not.toHaveBeenCalled()
  })

  it('改密换会话期间，和换好之后才返回的旧请求，都不算', async () => {
    rejected()
    setToken('old')
    let late: Promise<unknown> = Promise.resolve()
    await renewingSession(async () => {
      await expect(request('/tasks')).rejects.toThrow()
      late = request('/tasks').catch(() => {})
      setToken('new')
    })
    await late
    expect(getToken()).toBe('new')
    expect(expired).not.toHaveBeenCalled()
  })
})

it('通知会话变化时，读到的已经是新会话', () => {
  const seen: string[] = []
  const stop = registerSessionResetHandler(() => seen.push(getToken()))
  setToken('a')
  setToken('')
  stop()
  expect(seen).toEqual(['a', ''])
})
