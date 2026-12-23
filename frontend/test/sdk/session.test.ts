import { afterEach, describe, expect, it, vi } from 'vitest'
import { request } from '../../sdk/api/client'
import { getToken, renewingSession, setToken } from '../../sdk/api/session'

const page = { pathname: '/', href: '/' }
vi.stubGlobal('window', { location: page })

const rejected = () => vi.stubGlobal('fetch', vi.fn(async () => new Response('{"detail":"Unauthorized"}', { status: 401 })))

afterEach(() => {
  page.href = '/'
  setToken('')
})

describe('收到 401', () => {
  it('当前会话被拒绝：退出登录', async () => {
    rejected()
    setToken('current')
    await expect(request('/tasks')).rejects.toThrow()
    expect(getToken()).toBe('')
    expect(page.href).toBe('/login')
  })

  it('改密换会话期间，和换好之后才返回的旧请求，都不退出登录', async () => {
    rejected()
    setToken('old')
    let late: Promise<unknown> = Promise.resolve()
    await renewingSession(async () => {
      await expect(request('/tasks')).rejects.toThrow()
      expect(getToken()).toBe('old')
      late = request('/tasks').catch(() => {})
      setToken('new')
    })
    await late
    expect(getToken()).toBe('new')
    expect(page.href).toBe('/')
  })
})
