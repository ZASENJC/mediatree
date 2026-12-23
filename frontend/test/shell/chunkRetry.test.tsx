// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { FeatureErrorFallback } from '../../shell/modules/FeatureErrorBoundary'
import type { FeatureDescriptor, RawFeatureModule } from '../../shell/modules/descriptor'
import { createBuiltinLoader } from '../../shell/modules/loaders'

const home = { id: 'home', source: 'builtin' } as FeatureDescriptor
const module = { id: 'home' } as RawFeatureModule

beforeEach(() => { vi.useFakeTimers() })
afterEach(() => { vi.useRealTimers() })

it('页面脚本第一次没取到：稍等再取一次', async () => {
  const load = vi.fn().mockRejectedValueOnce(new TypeError('Failed to fetch')).mockResolvedValue(module)
  const result = createBuiltinLoader({ home: load }).load(home)
  await vi.runAllTimersAsync()
  await expect(result).resolves.toBe(module)
  expect(load).toHaveBeenCalledTimes(2)
})

it('两次都没取到：显示中文说明，按钮是重新加载整页', async () => {
  const load = vi.fn().mockRejectedValue(new TypeError('Failed to fetch'))
  const failure = createBuiltinLoader({ home: load }).load(home).then(() => null, (error: Error) => error)
  await vi.runAllTimersAsync()
  expect(load).toHaveBeenCalledTimes(2)

  const element = document.createElement('div')
  const root = createRoot(element)
  const error = await failure
  act(() => root.render(createElement(FeatureErrorFallback, { featureId: 'home', error, onRetry: () => {} })))
  expect(element.textContent).toContain('页面没有加载出来')
  expect(element.textContent).not.toContain('Failed to fetch')
  expect(element.querySelector('button')?.textContent).toBe('重新加载')
  act(() => root.unmount())
})
