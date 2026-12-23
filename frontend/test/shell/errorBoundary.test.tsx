// @vitest-environment jsdom
/**
 * OBS-6: the app had **no** error boundary at all, so a single render exception
 * white-screened everything. `03-contracts.md` §9 requires one wrapper per feature
 * mount point: "加载或渲染失败时，只在该区域显示错误和"重试"按钮".
 *
 * Two layers are tested here, because they catch different failures:
 * - `FeatureErrorBoundary` catches a **render** throw (React's own mechanism);
 * - `FeatureMountPoint` catches a **load/mount** reject (which never reaches React)
 *   and, crucially, keeps the rest of the page — nav and the other feature roots —
 *   working.
 */
import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { createElement } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { FeatureErrorBoundary, FeatureErrorFallback } from '../../shell/modules/FeatureErrorBoundary'
import { FeatureMountPoint } from '../../shell/modules/FeatureMountPoint'
import { FeatureRuntime, PlaybackLock } from '../../shell/modules/runtime'
import { createLifetime } from '../../sdk/context/lifetime'
import type { FeatureContext } from '../../sdk/context/types'
import { FeatureLoadError, type FeatureDescriptor, type FeatureLoader } from '../../shell/modules/descriptor'

const mounted: Root[] = []
const container = () => {
  const element = document.createElement('div')
  document.body.appendChild(element)
  const root = createRoot(element)
  mounted.push(root)
  return { element, root }
}

afterEach(async () => {
  for (const root of mounted.splice(0)) {
    await act(async () => {
      root.unmount()
    })
  }
  document.body.innerHTML = ''
  vi.restoreAllMocks()
})

/** Swallows React's error log so the test output stays readable. */
function silenceConsole() {
  return {
    error: vi.spyOn(console, 'error').mockImplementation(() => {}),
    warn: vi.spyOn(console, 'warn').mockImplementation(() => {}),
  }
}

function Boom(): never {
  throw new Error('render exploded')
}

describe('FeatureErrorBoundary — 渲染错误只影响该区域', () => {
  it('renders the fallback with a 重试 button and does not rethrow', async () => {
    const { error } = silenceConsole()
    const { element, root } = container()

    await act(async () => {
      root.render(
        createElement(
          'div',
          null,
          createElement('span', { id: 'sibling' }, 'still here'),
          createElement(FeatureErrorBoundary, { featureId: 'home' }, createElement(Boom)),
        ),
      )
    })

    expect(error).toHaveBeenCalled()
    const fallback = element.querySelector('[data-mt-feature-error="home"]')
    expect(fallback).not.toBeNull()
    expect(fallback?.textContent).toContain('这个区域加载失败')
    expect(fallback?.textContent).toContain('重试')
    // The sibling outside the boundary is untouched: this is the whole point.
    expect(element.querySelector('#sibling')?.textContent).toBe('still here')
  })

  it('calls onReset and re-renders the children after 重试', async () => {
    silenceConsole()
    const { element, root } = container()
    let shouldThrow = true
    const onReset = vi.fn(() => {
      shouldThrow = false
    })

    function Maybe(): ReturnType<typeof createElement> {
      if (shouldThrow) throw new Error('first render fails')
      return createElement('p', { id: 'ok' }, 'recovered')
    }

    await act(async () => {
      root.render(createElement(FeatureErrorBoundary, { featureId: 'home', onReset }, createElement(Maybe)))
    })
    expect(element.querySelector('[data-mt-feature-error]')).not.toBeNull()

    const button = element.querySelector('button')
    expect(button?.textContent).toBe('重试')
    await act(async () => {
      button?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })

    expect(onReset).toHaveBeenCalledTimes(1)
    expect(element.querySelector('#ok')?.textContent).toBe('recovered')
    expect(element.querySelector('[data-mt-feature-error]')).toBeNull()
  })

  it('renders the message from the error object', () => {
    const { root } = container()
    const element = document.createElement('div')
    document.body.appendChild(element)
    const standalone = createRoot(element)
    mounted.push(standalone)

    act(() => {
      standalone.render(
        createElement(FeatureErrorFallback, {
          featureId: 'detail',
          error: new Error('模块加载失败'),
          onRetry: () => {},
        }),
      )
    })
    expect(element.textContent).toContain('模块加载失败')
    expect(element.querySelector('[role="alert"]')).not.toBeNull()
    void root
  })
})

describe('FeatureMountPoint — 加载/挂载失败只影响该区域', () => {
  function makeRuntime(loader: FeatureLoader): FeatureRuntime {
    return new FeatureRuntime({
      loader,
      createContext: (): FeatureContext => ({ lifetime: createLifetime('test') }) as unknown as FeatureContext,
    })
  }

  const home = (overrides: Partial<FeatureDescriptor> = {}): FeatureDescriptor => ({
    id: 'home',
    version: '1.0.00',
    kind: 'frontend-feature',
    source: 'builtin',
    entry: 'builtin:home',
    css: [],
    routes: ['/'],
    requires_api: [],
    ...overrides,
  })

  it('shows the error and a 重试 button in that region only', async () => {
    silenceConsole()
    const runtime = makeRuntime({
      load: async () => {
        throw new FeatureLoadError('home', 'fetch', 'entry 404')
      },
    })
    const { element, root } = container()

    await act(async () => {
      root.render(
        createElement(
          'div',
          null,
          createElement('nav', { id: 'nav' }, '导航还在'),
          createElement(FeatureMountPoint, {
            featureId: 'home',
            descriptor: home(),
            runtime,
            props: { params: {}, search: '' },
            active: true,
          }),
        ),
      )
    })

    const region = element.querySelector('[data-mt-feature-region="home"]')
    expect(region?.querySelector('[data-mt-feature-error="home"]')?.textContent).toContain('重试')
    // Navigation and the rest of the page are unaffected.
    expect(element.querySelector('#nav')?.textContent).toBe('导航还在')
  })

  it('recovers when the retry succeeds', async () => {
    silenceConsole()
    let attempts = 0
    const runtime = makeRuntime({
      load: async () => {
        attempts += 1
        if (attempts === 1) throw new FeatureLoadError('home', 'fetch', 'entry 404')
        return {
          id: 'home',
          version: '1.0.00',
          sdk: '1',
          routes: ['/'],
          mount: (el: HTMLElement) => {
            el.textContent = 'mounted on retry'
          },
          dispose: () => {},
        }
      },
    })
    const { element, root } = container()

    await act(async () => {
      root.render(
        createElement(FeatureMountPoint, {
          featureId: 'home',
          descriptor: home(),
          runtime,
          props: { params: {}, search: '' },
          active: true,
        }),
      )
    })
    expect(element.querySelector('[data-mt-feature-error]')).not.toBeNull()

    const button = element.querySelector('[data-mt-feature-error] button')
    await act(async () => {
      button?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    // Give the retry's promise chain a turn.
    await act(async () => {
      await Promise.resolve()
    })

    expect(element.querySelector('[data-mt-feature-root="home"]')?.textContent).toBe('mounted on retry')
  })

  it('does not mount while inactive, and unmounts when it goes inactive', async () => {
    silenceConsole()
    const dispose = vi.fn()
    const runtime = makeRuntime({
      load: async () => ({
        id: 'home',
        version: '1.0.00',
        sdk: '1',
        routes: ['/'],
        mount: (el: HTMLElement) => {
          el.textContent = 'alive'
        },
        dispose,
      }),
    })
    const { element, root } = container()

    await act(async () => {
      root.render(
        createElement(FeatureMountPoint, {
          featureId: 'home',
          descriptor: home(),
          runtime,
          props: { params: {}, search: '' },
          active: false,
        }),
      )
    })
    expect(element.querySelector('[data-mt-feature-root="home"]')?.textContent).toBe('')

    await act(async () => {
      root.render(
        createElement(FeatureMountPoint, {
          featureId: 'home',
          descriptor: home(),
          runtime,
          props: { params: {}, search: '' },
          active: true,
        }),
      )
    })
    expect(element.querySelector('[data-mt-feature-root="home"]')?.textContent).toBe('alive')

    await act(async () => {
      root.render(
        createElement(FeatureMountPoint, {
          featureId: 'home',
          descriptor: home(),
          runtime,
          props: { params: {}, search: '' },
          active: false,
        }),
      )
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(dispose).toHaveBeenCalled()
  })

  it('does not swap while the playback lock is held', async () => {
    silenceConsole()
    const lock = new PlaybackLock()
    const versions: string[] = []
    const runtime = makeRuntime({
      load: async (descriptor: FeatureDescriptor) => {
        versions.push(descriptor.version)
        return {
          id: descriptor.id,
          version: descriptor.version,
          sdk: '1',
          routes: ['/'],
          mount: (el: HTMLElement) => {
            el.textContent = descriptor.version
          },
          dispose: () => {},
        }
      },
    })
    const { element, root } = container()
    const player = home({ id: 'player', entry: 'builtin:player' })

    await act(async () => {
      root.render(
        createElement(FeatureMountPoint, {
          featureId: 'player',
          descriptor: player,
          runtime,
          playbackLock: lock,
          props: { params: {}, search: '' },
          active: true,
        }),
      )
    })
    expect(element.querySelector('[data-mt-feature-root="player"]')?.textContent).toBe('1.0.00')

    lock.acquire()
    await act(async () => {
      root.render(
        createElement(FeatureMountPoint, {
          featureId: 'player',
          descriptor: home({ id: 'player', version: '2.0.00', entry: 'builtin:player@2' }),
          runtime,
          playbackLock: lock,
          props: { params: {}, search: '' },
          active: true,
        }),
      )
    })
    await act(async () => {
      await Promise.resolve()
    })

    // Still on the old version while the lock is held (§6.2 播放锁定).
    expect(element.querySelector('[data-mt-feature-root="player"]')?.textContent).toBe('1.0.00')
    expect(versions).toEqual(['1.0.00'])
  })
})
