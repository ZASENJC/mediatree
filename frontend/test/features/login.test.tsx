// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, it, vi } from 'vitest'
import Login from '../../features/login/Login'
import { api, setToken } from '../../sdk/api'

afterEach(() => {
  setToken('')
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

it('停在登录页时，另一个标签页登录后自动恢复', async () => {
  const reload = vi.fn()
  vi.stubGlobal('location', { pathname: '/browse', search: '', href: '/browse', reload })
  vi.spyOn(api, 'authStatus').mockResolvedValue({ need_auth: true, auth_configured: true })
  const root = createRoot(document.createElement('div'))
  await act(async () => root.render(createElement(Login)))

  window.dispatchEvent(new Event('storage'))
  expect(reload).not.toHaveBeenCalled()
  localStorage.setItem('mediatree_token', 'from-other-tab')
  window.dispatchEvent(new Event('storage'))
  expect(reload).toHaveBeenCalledOnce()
  await act(async () => root.unmount())
})
