// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { getToken, setToken } from '../../sdk/api/session'
import { createShellHistory } from '../../shell/modules/history'
import { signOutOnExpiry } from '../../shell/modules/sessionExpiry'
import { createShellFeatureContext } from '../../shell/modules/shellContext'

let playing = false
const listeners = new Set<() => void>()
const setPlaying = (value: boolean) => {
  playing = value
  listeners.forEach(listener => listener())
}
let stop = () => {}

beforeEach(() => {
  playing = false
  vi.stubGlobal('fetch', vi.fn(async () => new Response('{"detail":"Unauthorized"}', { status: 401 })))
  setToken('current')
  stop = signOutOnExpiry({
    playbackSnapshot: () => ({ playing, holders: 0, fontUrl: null, pending: [] }),
    subscribePlayback: cb => {
      listeners.add(cb)
      return () => { listeners.delete(cb) }
    },
  })
})
afterEach(() => {
  stop()
  setToken('')
  vi.unstubAllGlobals()
})

const featureRequest = () => createShellFeatureContext({
  featureId: 'home',
  shellVersion: '0',
  contractVersion: '1',
  history: createShellHistory(),
  host: { shellVersion: '0', capabilities: async () => ({ shellVersion: '0', modules: {}, capabilities: {} }), moduleStatus: () => 'unknown' },
  themeTokens: () => ({}),
}).api.get('/movies').catch(() => {})

describe('会话失效', () => {
  it('功能包自己的请求收到 401 也会退出登录', async () => {
    await featureRequest()
    expect(getToken()).toBe('')
  })

  it('正在播放时先不退出，停下来再退出', async () => {
    setPlaying(true)
    await featureRequest()
    expect(getToken()).toBe('current')
    setPlaying(false)
    expect(getToken()).toBe('')
  })

  it('播放期间已经换了新会话，停下来后不退出', async () => {
    setPlaying(true)
    await featureRequest()
    setToken('new')
    setPlaying(false)
    expect(getToken()).toBe('new')
  })
})
