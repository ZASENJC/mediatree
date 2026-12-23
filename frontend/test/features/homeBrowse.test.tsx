// @vitest-environment jsdom
/**
 * F4a acceptance: the two migrated feature packages behave like packages.
 *
 * The tests drive the **real shell runtime** (`shell/modules/runtime.ts`) rather
 * than calling `mount`/`dispose` by hand, because `04-hot-swap.md` §6.2 defines the
 * sequence as a whole:
 *
 * ```
 * snapshot() → dispose() → lifetime.dispose()      (§6.2 teardown, §6.3 counters)
 * snapshot() → dispose() → mount(el, ctx, props, snapshot)   (§6.2 hot swap)
 * ```
 *
 * Asserting the packages directly would let a package leak a timer and still look
 * green, because the *shell* is what releases the lifetime. Going through the
 * runtime is what makes "all counters zero" mean what §6.3 means.
 *
 * Three acceptance items are covered:
 *
 * 1. **Unload check from a non-zero mount** — every counter is asserted `> 0`
 *    while mounted, then zero after unmount. A check that starts at zero proves
 *    nothing.
 * 2. **Snapshot round trip** — scroll position + sort survive `snapshot()` →
 *    unmount → `mount(snapshot)`.
 * 3. **OBS-1 search race** — a slow response for an older query cannot overwrite a
 *    newer one, and unmounting cancels what is in flight.
 */

import { act } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createFeatureContext } from '../../sdk/context/createFeatureContext'
import { createMutableSession } from '../../sdk/context/session'
import { createMemoryStorage } from '../sdk/helpers'
import { FeatureRuntime } from '../../shell/modules/runtime'
import type { FeatureDescriptor, RawFeatureModule } from '../../shell/modules/descriptor'
import type { FeatureContext } from '../../sdk/context/types'
import { createHomeFeature } from '../../features/home'
import { createBrowseFeature } from '../../features/browse'
import { createHomeRuntime } from '../../features/home/runtime'
import type { HomeSnapshot } from '../../features/home/runtime'
import type { BrowseSnapshot } from '../../features/browse/runtime'

interface Deferred<T> {
  promise: Promise<T>
  resolve(value: T): void
  reject(error: unknown): void
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

interface FetchCall {
  url: string
  init: RequestInit
}

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  })
}

/** Deterministic backend: what the frozen Python API returns for these routes. */
function bodyFor(url: string): unknown {
  if (url.includes('/folders')) {
    return {
      tree: [
        {
          name: 'Show A',
          path: '/media/Show A',
          is_leaf: false,
          movie_count: 3,
          created_max: '2024-01-01T00:00:00',
        },
      ],
    }
  }
  if (url.includes('/recent-watched')) {
    return {
      movies: [
        {
          id: 1,
          path: '/media/Show A/S01E01.mkv',
          code: 'A-1',
          title: 'Episode One',
          tmdb_type: 'tv',
          tmdb_season: 1,
          tmdb_episode: 1,
          progress_percent: 40,
        },
      ],
      total: 1,
    }
  }
  if (url.includes('/media-roots')) {
    return { items: [{ path: '/media', label: 'media', movie_count: 3, scraper: 'auto' }] }
  }
  if (url.includes('/scrapers')) return { items: [] }
  if (url.includes('/movies')) {
    return {
      movies: [
        {
          id: 7,
          path: '/media/Show A/S01E02.mkv',
          code: 'A-2',
          title: 'Episode Two',
          duration: 24,
          tags: ['watched'],
          progress_percent: 100,
        },
      ],
      total: 1,
    }
  }
  if (url.includes('/loose-movies')) return { movies: [], total: 0 }
  if (url.includes('/search-scrape')) return { results: [] }
  return {}
}

/**
 * Honours the request's `AbortSignal` the way a real `fetch` does: an aborted
 * request rejects with `AbortError` instead of hanging. Without this a test that
 * disposes mid-flight would wait forever, and — more importantly — a package that
 * failed to abort would still *look* fine.
 */
function abortable(promise: Promise<Response>, signal?: AbortSignal | null): Promise<Response> {
  if (!signal) return promise
  if (signal.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'))
  return new Promise<Response>((resolve, reject) => {
    const onAbort = () => reject(new DOMException('Aborted', 'AbortError'))
    signal.addEventListener('abort', onAbort, { once: true })
    promise.then(
      value => {
        signal.removeEventListener('abort', onAbort)
        resolve(value)
      },
      error => {
        signal.removeEventListener('abort', onAbort)
        reject(error)
      },
    )
  })
}

function createFetch(override?: (url: string, init?: RequestInit) => Promise<Response> | null) {
  const calls: FetchCall[] = []
  const impl = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const call: FetchCall = { url: String(input), init: init ?? {} }
    calls.push(call)
    if (call.init.signal?.aborted) {
      return Promise.reject(new DOMException('Aborted', 'AbortError'))
    }
    const overridden = override?.(call.url, call.init)
    const base = overridden ?? Promise.resolve(jsonResponse(bodyFor(call.url)))
    return abortable(base, call.init.signal)
  }) as unknown as typeof fetch & { calls: FetchCall[] }
  ;(impl as unknown as { calls: FetchCall[] }).calls = calls
  return impl as typeof fetch & { calls: FetchCall[] }
}

interface Mounted {
  runtime: FeatureRuntime
  context: FeatureContext
  element: HTMLElement
  featureId: string
  unmount(): Promise<unknown>
}

const cleanups: Array<() => Promise<void> | void> = []

afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) {
    // A React root cannot be unmounted outside `act` without React warning — and
    // the warning is the useful signal here: an unmount that schedules work is
    // exactly what `04 §6.3` is about.
    await act(async () => {
      await cleanup()
    })
  }
  document.body.innerHTML = ''
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

/**
 * Mounts a package through the shell runtime, exactly the way
 * `FeatureMountPoint` does: the loader returns the module, the runtime creates a
 * fresh `FeatureContext` (fresh lifetime + cache) per mount.
 */
async function mountThroughRuntime(options: {
  featureId: string
  module: RawFeatureModule
  descriptor?: Partial<FeatureDescriptor>
  fetchImpl?: ReturnType<typeof createFetch>
  props?: { params: Record<string, string>; search: string }
  snapshot?: unknown
  excluded?: string[]
}): Promise<Mounted> {
  const fetchImpl = options.fetchImpl ?? createFetch()
  const session = createMutableSession({
    token: 'tok-feature',
    activeLibrary: '/media',
    serverUrl: 'https://s1',
  })
  const local = createMemoryStorage()
  const sessionStore = createMemoryStorage()
  ;(options as unknown as { local?: unknown }).local = local
  if (options.excluded) local.setItem('mediatree_excluded', JSON.stringify(options.excluded))

  const element = document.createElement('div')
  document.body.appendChild(element)

  let context: FeatureContext | null = null
  const runtime = new FeatureRuntime({
    loader: { load: async () => options.module },
    createContext: () =>
      createFeatureContext({
        featureId: options.featureId,
        contractVersion: '1.0.0',
        session,
        storage: { localStorage: local, sessionStorage: sessionStore },
        fetchImpl,
        apiBase: () => 'https://s1/api',
        navigation: {
          navigate() {},
          current: () => ({
            pathname: options.featureId === 'home' ? '/' : '/browse',
            search: '',
            state: null,
          }),
          subscribe: () => () => {},
        },
      }),
  })

  const descriptor: FeatureDescriptor = {
    id: options.featureId,
    version: options.module.version ?? '1.1.01',
    kind: 'frontend-feature',
    source: 'builtin',
    entry: `builtin:${options.featureId}`,
    css: [],
    routes: options.module.routes ?? [],
    requires_api: [],
    ...options.descriptor,
  }

  await act(async () => {
    await runtime.mount(descriptor, element, {
      props: options.props ?? { params: {}, search: '' },
      snapshot: options.snapshot,
    })
  })
  await flush()

  // Reach the live context through the runtime's own stats accessor's sibling:
  // `mount()` returns the record.
  const mounted = runtime as unknown as { mounted: Map<string, { context: FeatureContext }> }
  context = mounted.mounted.get(options.featureId)!.context

  const handle: Mounted = {
    runtime,
    context,
    element,
    featureId: options.featureId,
    unmount: () => runtime.unmount(options.featureId, { snapshot: true }),
  }
  cleanups.push(async () => {
    await runtime.disposeAll().catch(() => {})
    element.remove()
  })
  return handle
}

/**
 * Lets promises settle and React commit.
 *
 * The data loads are `fetch` → `.then` → `setState` chains started from effects,
 * so a few microtask turns are not enough and the trailing commits would land
 * outside `act()` (React warns, and a real leak could hide in the noise). A zero
 * millisecond timer inside `act` drains the whole microtask queue plus React's
 * scheduler in one go.
 */
const flush = async () => {
  for (let i = 0; i < 3; i += 1) {
    await act(async () => {
      await new Promise(resolve => setTimeout(resolve, 0))
    })
  }
}

/** Waits for a real animation frame (jsdom's rAF is a ~16 ms timer). */
const nextFrame = async () => {
  await act(async () => {
    await new Promise(resolve => setTimeout(resolve, 32))
  })
}

/**
 * The four §6.3 counters, read from the runtime — which is what the acceptance
 * check reads (`window.__MT_SHELL__.stats(id)`).
 */
function stats(handle: Mounted) {
  const live = handle.runtime.stats(handle.featureId)
  expect(live).not.toBeNull()
  return live!
}

/** Unmounts and returns the §6.3 counters read **after** the teardown. */
async function unmountAndReadStats(handle: Mounted) {
  await act(async () => {
    await handle.unmount()
  })
  return stats(handle)
}

// ─── home ───────────────────────────────────────────────────────────────────

describe('home feature package — FeatureModule contract (03 §9)', () => {
  it('declares id / version / sdk / routes / mount / snapshot / dispose', () => {
    const home = createHomeFeature('1.1.01')
    expect(home.id).toBe('home')
    expect(home.sdk).toBe('1')
    expect(home.version).toBe('1.1.01')
    expect(home.routes).toEqual(['/'])
    expect(typeof home.mount).toBe('function')
    expect(typeof home.update).toBe('function')
    expect(typeof home.snapshot).toBe('function')
    expect(typeof home.dispose).toBe('function')
  })

  it('renders the pre-F4 home markup from ctx.api data', async () => {
    const fetchImpl = createFetch()
    const handle = await mountThroughRuntime({
      featureId: 'home',
      module: createHomeFeature('1.1.01') as unknown as RawFeatureModule,
      fetchImpl,
    })

    expect(handle.element.querySelector('.home-page')).not.toBeNull()
    expect(handle.element.querySelector('.home-continue-strip')).not.toBeNull()
    expect(handle.element.querySelector('.home-section-separator')).not.toBeNull()
    const grid = handle.element.querySelector('.home-poster-grid.media-grid')
    expect(grid).not.toBeNull()
    // B11 §2.1 S14: the package owns its grids; the shell driver skips them.
    expect(grid!.getAttribute('data-media-grid-motion')).toBe('feature')

    // Every read went through ctx.api, i.e. with the session's bearer token.
    expect(fetchImpl.calls.length).toBeGreaterThan(0)
    expect(
      fetchImpl.calls.every(
        call => (call.init.headers as Record<string, string>)?.Authorization === 'Bearer tok-feature',
      ),
    ).toBe(true)
  })

  it('returns every §6.3 counter to zero after dispose, from a NON-ZERO mount', async () => {
    const handle = await mountThroughRuntime({
      featureId: 'home',
      module: createHomeFeature('1.1.01') as unknown as RawFeatureModule,
    })

    // ── the mounted state is non-zero, otherwise "all zeros" proves nothing ──
    const mounted = stats(handle)
    expect(mounted.disposed).toBe(false)
    // 4 disposers: frame scheduler + grid motion + api cache subscription +
    // media-token subscription. 1 listener: the grid-motion resize watcher.
    expect(mounted.disposers).toBeGreaterThan(0)
    expect(mounted.listeners).toBeGreaterThan(0)
    const lifetimeBefore = handle.context.lifetime.stats()
    expect(lifetimeBefore.disposers).toBeGreaterThan(0)
    console.info('[F4a] home mounted counters', JSON.stringify(mounted))

    const after = await unmountAndReadStats(handle)
    console.info('[F4a] home post-dispose counters', JSON.stringify(after))
    expect(after).toMatchObject({
      timeouts: 0,
      intervals: 0,
      listeners: 0,
      disposers: 0,
      disposed: true,
    })
  })

  it('封面还是远程地址时稍后重取，换成缓存到本地的图，其他目录不变', async () => {
    let requests = 0
    const folder = (name: string, cover: string) => ({ name, path: name, media_root: '/media', is_leaf: true, movie_count: 1, random_cover: cover })
    const fetchImpl = createFetch(url => {
      if (!url.includes('/folders')) return null
      requests += 1
      return Promise.resolve(jsonResponse({
        tree: requests === 1
          ? [folder('刚刮削', 'https://img.example/a.jpg'), folder('早有封面', '/api/cached-cover/b1')]
          : [folder('刚刮削', '/api/cached-cover/a1'), folder('早有封面', '/api/cached-cover/b2')],
      }))
    })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'], shouldAdvanceTime: true, advanceTimeDelta: 20 })
    try {
      const handle = await mountThroughRuntime({ featureId: 'home', module: createHomeFeature('1.1.01') as unknown as RawFeatureModule, fetchImpl })
      const images = () => [...handle.element.querySelectorAll<HTMLImageElement>('.home-poster-cover img')]
      expect(images()[0].src).toContain('https://img.example/a.jpg')
      await act(async () => { images()[0].dispatchEvent(new Event('error')) })
      expect(images()[0].style.display).toBe('none')

      await act(async () => { await vi.advanceTimersByTimeAsync(2100) })
      expect(images()[0].src).toContain('/api/cached-cover/a1')
      expect(images()[0].style.display).toBe('')
      expect(images()[1].src).toContain('/api/cached-cover/b1')

      await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
      expect(requests).toBe(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it('右键菜单用过一次后还能再打开，开着时可以换到另一张卡片', async () => {
    const folder = (name: string) => ({ name, path: name, media_root: '/media', is_leaf: true, movie_count: 1 })
    const fetchImpl = createFetch(url => (url.includes('/folders') ? Promise.resolve(jsonResponse({ tree: [folder('甲'), folder('乙')] })) : null))
    const handle = await mountThroughRuntime({ featureId: 'home', module: createHomeFeature('1.1.01') as unknown as RawFeatureModule, fetchImpl })
    const cards = handle.element.querySelectorAll('.home-poster-card')
    const menu = () => handle.element.querySelector<HTMLElement>('[role=menu]')
    const rightClick = async (card: Element, clientX: number) => {
      await act(async () => { card.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX })) })
      await nextFrame()
    }
    await rightClick(cards[0], 10)
    expect(menu()).not.toBeNull()
    await act(async () => { document.body.click() })
    expect(menu()).toBeNull()

    await rightClick(cards[0], 10)
    expect(menu()?.style.left).toBe('10px')
    await rightClick(cards[1], 30)
    expect(menu()?.style.left).toBe('30px')
  })

  describe('DIFF-122 直接放在媒体库根目录的影片', () => {
    const loose = (id: number) => ({ id, path: `/media/${id}.mkv`, code: `片${id}`, title: `片${id}`, media_root: '/media', folder_levels: '' })
    const mountHome = (looseMovies: (url: string) => Response, folders: unknown[] = [], excluded?: string[]) => {
      vi.stubGlobal('fetch', async () => jsonResponse({ items: [] }))
      const fetchImpl = createFetch(url => {
        if (url.includes('/loose-movies')) return Promise.resolve(looseMovies(url))
        return url.includes('/folders') ? Promise.resolve(jsonResponse({ tree: folders })) : null
      })
      return mountThroughRuntime({ featureId: 'home', module: createHomeFeature('1.1.01') as unknown as RawFeatureModule, fetchImpl, excluded, props: { params: {}, search: '?sort=name' } })
        .then(handle => ({ ...handle, requests: () => fetchImpl.calls.map(call => call.url).filter(url => url.includes('/loose-movies')) }))
    }
    const browseTree = async (looseMovies: () => Response, excluded?: string[]) => {
      const tree = [{ name: '.', path: '.', movie_count: 2 }, { name: '甲', path: '甲', movie_count: 1 }]
      const fetchImpl = createFetch(url => {
        if (url.includes('/loose-movies')) return Promise.resolve(looseMovies())
        return url.includes('/folders') ? Promise.resolve(jsonResponse({ tree })) : null
      })
      const browse = await mountThroughRuntime({ featureId: 'browse', module: createBrowseFeature('1.1.01') as unknown as RawFeatureModule, fetchImpl, excluded })
      return [...browse.element.querySelectorAll('input[type=checkbox] + span')].map(name => name.textContent)
    }
    const titles = (element: HTMLElement) => [...element.querySelectorAll('[aria-label="未归入文件夹的影片"] img')].map(image => image.getAttribute('alt'))

    it('排在文件夹后面，按当前的库和排序分批加载，点开进详情页', async () => {
      const visible: Array<() => void> = []
      vi.stubGlobal('IntersectionObserver', class {
        constructor(callback: (entries: Array<{ isIntersecting: boolean }>) => void) {
          visible.push(() => callback([{ isIntersecting: true }]))
        }
        observe() {}
        disconnect() {}
      })
      const all = Array.from({ length: 130 }, (_, index) => loose(index + 1))
      const home = await mountHome(url => {
        const query = new URL(url).searchParams
        const offset = Number(query.get('offset'))
        // 相邻两批之间新增了影片时，后一批会重复前一批的最后一部。
        return jsonResponse({ movies: all.slice(Math.max(0, offset - 1), offset + Number(query.get('limit'))), total: all.length })
      }, [{ name: '甲', path: '甲', media_root: '/media', is_leaf: true, movie_count: 1 }])

      const folder = home.element.querySelector('.home-poster-card')!
      const section = home.element.querySelector('[aria-label="未归入文件夹的影片"]')!
      expect(folder.compareDocumentPosition(section)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
      expect(titles(home.element)).toHaveLength(60)
      expect(home.requests()).toEqual(['https://s1/api/loose-movies?media_root=%2Fmedia&sort=name&offset=0&limit=60'])

      for (let batch = 0; batch < 2; batch += 1) {
        await act(async () => { visible[visible.length - 1]() })
        await flush()
      }
      expect(titles(home.element)).toEqual(all.map(movie => movie.code))
      expect(home.requests()).toHaveLength(3)

      const navigate = vi.spyOn(home.context, 'navigate')
      await act(async () => { section.querySelector<HTMLElement>('.media-grid-card a')!.click() })
      expect(navigate).toHaveBeenCalledWith('/detail/1')
    })

    it('只有这种影片的库不显示为空，也不显示小标题', async () => {
      const home = await mountHome(() => jsonResponse({ movies: [loose(1)], total: 1 }))
      expect(titles(home.element)).toEqual(['片1'])
      expect(home.element.textContent).not.toContain('未找到媒体文件')
      expect(home.element.querySelector('h2')?.textContent).not.toBe('未归入文件夹的影片')
    })

    const rootFolder = { name: '.', path: '.', media_root: '/media', is_leaf: true, movie_count: 2, display_title: '沙丘' }
    const notFound = () => new Response('{"detail":"Not Found"}', { status: 404, headers: { 'Content-Type': 'application/json' } })

    it('能单独列出时不再显示名叫“.”的文件夹', async () => {
      const home = await mountHome(() => jsonResponse({ movies: [loose(1)], total: 1 }), [rootFolder])
      expect(home.element.querySelectorAll('.home-poster-card')).toHaveLength(0)
      expect(titles(home.element)).toEqual(['片1'])
    })

    it('后端没有这个接口时保留这个文件夹，换成看得懂的名字，不能按同一部作品操作', async () => {
      const home = await mountHome(notFound, [rootFolder])
      const card = home.element.querySelector('.home-poster-card')!
      expect(card.textContent).toContain('未归入文件夹的影片')
      expect(card.textContent).not.toContain('沙丘')
      await act(async () => { card.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })) })
      await nextFrame()
      expect(home.element.querySelector('[role=menu]')).toBeNull()

      const navigate = vi.spyOn(home.context, 'navigate')
      const link = card.querySelector('a')!
      expect(link.getAttribute('href')).toBe('/folder?path=.&media_root=%2Fmedia')
      const click = async (init: MouseEventInit) => {
        const event = new MouseEvent('click', { bubbles: true, cancelable: true, ...init })
        await act(async () => { link.dispatchEvent(event) })
        return event
      }
      await click({ ctrlKey: true })
      expect(navigate).not.toHaveBeenCalled()
      expect((await click({})).defaultPrevented).toBe(true)
      expect(navigate).toHaveBeenCalledWith('/folder?path=.&media_root=%2Fmedia')
    })

    it('浏览页的目录树同样去掉或改名', async () => {
      expect(await browseTree(() => jsonResponse({ movies: [], total: 2 }))).toEqual(['甲'])
      expect(await browseTree(notFound)).toEqual(['未归入文件夹的影片', '甲'])
    })

    it('以前在浏览页取消勾选过的，首页照旧不显示，浏览页里还能勾回来', async () => {
      const answer = () => jsonResponse({ movies: [loose(1)], total: 1 })
      const home = await mountHome(answer, [rootFolder], ['.'])
      expect(home.element.textContent).toContain('未找到媒体文件')
      expect(await browseTree(answer, ['.'])).toEqual(['未归入文件夹的影片', '甲'])
    })

    it('后端没有这个接口时照旧显示空媒体库，不提示错误', async () => {
      const home = await mountHome(notFound)
      expect(home.element.textContent).toContain('未找到媒体文件')
      expect(home.element.querySelector('[role=alert]')).toBeNull()
    })

    it('接口暂时出错时说明原因，不说成空媒体库', async () => {
      const home = await mountHome(() => new Response('{"detail":"影片目录正在重启"}', { status: 503, headers: { 'Content-Type': 'application/json' } }))
      expect(home.element.querySelector('[role=alert]')?.textContent).toContain('暂时无法加载')
      expect(home.element.textContent).not.toContain('未找到媒体文件')
    })
  })

  it('cancels in-flight requests on dispose instead of writing into a dead tree', async () => {
    const pending = deferred<Response>()
    const signals: AbortSignal[] = []
    const fetchImpl = createFetch((_url, init) => {
      const signal = init?.signal
      if (signal) signals.push(signal)
      return pending.promise.then(() => jsonResponse({ tree: [] }))
    })

    const handle = await mountThroughRuntime({
      featureId: 'home',
      module: createHomeFeature('1.1.01') as unknown as RawFeatureModule,
      fetchImpl,
    })

    expect(signals.length).toBeGreaterThan(0)
    expect(signals.some(signal => signal.aborted)).toBe(false)

    await act(async () => {
      await handle.unmount()
    })

    // `ctx.lifetime.signal` aborts on dispose, and every request was bound to it
    // (`apiClient.ts::combineSignals`), so nothing lands on the dead page.
    expect(signals.every(signal => signal.aborted)).toBe(true)
  })

  it('restores scroll position and sort after snapshot() → dispose() → mount(snapshot)', async () => {
    const scrollTo = vi.fn()
    window.scrollTo = scrollTo
    Object.defineProperty(window, 'scrollY', { value: 640, configurable: true })

    const first = await mountThroughRuntime({
      featureId: 'home',
      module: createHomeFeature('1.1.01') as unknown as RawFeatureModule,
      props: { params: {}, search: '?sort=name' },
    })

    const home = createHomeFeature('1.1.01')
    // Snapshot through the real §6.2 sequence: the runtime calls `snapshot()`
    // before `dispose()` and returns it from `unmount({ snapshot: true })`.
    void home
    const snapshot = (await act(async () => first.unmount())) as HomeSnapshot
    expect(snapshot.sort).toBe('name')
    expect(snapshot.scrollY).toBe(640)
    expect(typeof snapshot.searchQuery).toBe('string')

    // A new version of the same package mounted with that snapshot.
    const second = await mountThroughRuntime({
      featureId: 'home',
      module: createHomeFeature('1.1.01') as unknown as RawFeatureModule,
      props: { params: {}, search: '?sort=name' },
      snapshot,
    })
    await nextFrame()

    expect(scrollTo).toHaveBeenCalledWith(0, 640)
    expect(second.element.querySelector('.home-page')).not.toBeNull()
  })

  it('keeps the sort and the search keyword in the snapshot', async () => {
    const handle = await mountThroughRuntime({
      featureId: 'home',
      module: createHomeFeature('1.1.01') as unknown as RawFeatureModule,
      props: { params: {}, search: '?sort=release_date_desc' },
    })
    const snapshot = (await act(async () => handle.unmount())) as HomeSnapshot
    expect(snapshot.sort).toBe('release_date_desc')
    expect(snapshot).toHaveProperty('searchQuery')
    expect(snapshot).toHaveProperty('scrollKey')
  })
})

// ─── browse ─────────────────────────────────────────────────────────────────

describe('browse feature package — FeatureModule contract (03 §9)', () => {
  it('浏览页的目录树：子目录很多时先画一批，滚到时再补', async () => {
    let reachEnd = () => {}
    vi.stubGlobal('IntersectionObserver', class {
      constructor(callback: (entries: Array<{ isIntersecting: boolean }>) => void) {
        reachEnd = () => callback([{ isIntersecting: true }])
      }
      observe() {}
      disconnect() {}
    })
    const children = Array.from({ length: 450 }, (_, index) => ({ name: `目录${index}`, path: `甲/目录${index}`, movie_count: 1, children: [] }))
    const fetchImpl = createFetch(url => url.includes('/folders')
      ? Promise.resolve(jsonResponse({ tree: [{ name: '甲', path: '甲', movie_count: 450, children }] }))
      : null)
    const browse = await mountThroughRuntime({ featureId: 'browse', module: createBrowseFeature('1.1.01') as unknown as RawFeatureModule, fetchImpl })
    const rows = () => [...browse.element.querySelectorAll('input[type=checkbox] + span')].map(name => name.textContent)
    expect(rows()).toHaveLength(201)
    for (const length of [401, 451]) {
      await act(async () => reachEnd())
      expect(rows()).toHaveLength(length)
    }
    expect(rows()[450]).toBe('目录449')
  })

  it('declares id / version / sdk / routes', () => {
    const browse = createBrowseFeature('1.1.01')
    expect(browse.id).toBe('browse')
    expect(browse.sdk).toBe('1')
    expect(browse.routes).toEqual(['/browse'])
  })

  it('renders the pre-F4 browse markup and keeps the live sort list', async () => {
    const handle = await mountThroughRuntime({
      featureId: 'browse',
      module: createBrowseFeature('1.1.01') as unknown as RawFeatureModule,
    })

    expect(handle.element.querySelector('.home-aligned-page.browse-page')).not.toBeNull()
    expect(handle.element.querySelector('.home-section-header.browse-library-header')).not.toBeNull()
    const grid = handle.element.querySelector('.home-poster-grid.media-grid')
    expect(grid).not.toBeNull()
    expect(grid!.getAttribute('data-media-grid-motion')).toBe('feature')
    // B11 §8: `sdk/sortOptions.ts` is a live file; the sort control still uses it.
    const trigger = handle.element.querySelector('[aria-label^="排序方式"]')
    expect(trigger).not.toBeNull()
    expect(handle.element.querySelector('.glass-card.media-grid-card')).not.toBeNull()
  })

  it('lists only the folders of the library in use', async () => {
    const asked: string[] = []
    const fetchImpl = createFetch(url => {
      if (url.includes('/folders')) asked.push(new URL(url).search)
      return null
    })
    await mountThroughRuntime({
      featureId: 'browse',
      module: createBrowseFeature('1.1.01') as unknown as RawFeatureModule,
      fetchImpl,
    })
    expect(new Set(asked)).toEqual(new Set(['?media_root=%2Fmedia']))
  })

  it('returns every §6.3 counter to zero after dispose, from a NON-ZERO mount', async () => {
    const handle = await mountThroughRuntime({
      featureId: 'browse',
      module: createBrowseFeature('1.1.01') as unknown as RawFeatureModule,
    })

    const mounted = stats(handle)
    expect(mounted.disposed).toBe(false)
    expect(mounted.disposers).toBeGreaterThan(0)
    expect(mounted.listeners).toBeGreaterThan(0)
    console.info('[F4a] browse mounted counters', JSON.stringify(mounted))

    // Open the mobile folder drawer: that schedules the package's exit timer,
    // i.e. a lifetime timeout is live when the unmount starts.
    const opener = Array.from(handle.element.querySelectorAll('button')).find(
      button => button.getAttribute('aria-label') === '打开文件夹',
    )
    expect(opener).toBeTruthy()
    await act(async () => {
      opener!.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await flush()
    // The drawer's exit timer and the opening animation are lifetime timers, i.e.
    // part of what §6.3 counts.
    expect(handle.context.lifetime.stats().timeouts).toBeGreaterThan(0)

    const after = await unmountAndReadStats(handle)
    console.info('[F4a] browse post-dispose counters', JSON.stringify(after))
    expect(after).toMatchObject({
      timeouts: 0,
      intervals: 0,
      listeners: 0,
      disposers: 0,
      disposed: true,
    })
  })

  it('restores scroll + sort + page after snapshot() → dispose() → mount(snapshot)', async () => {
    const scrollTo = vi.fn()
    window.scrollTo = scrollTo
    Object.defineProperty(window, 'scrollY', { value: 320, configurable: true })

    const first = await mountThroughRuntime({
      featureId: 'browse',
      module: createBrowseFeature('1.1.01') as unknown as RawFeatureModule,
      props: { params: {}, search: '?sort=release_date_desc' },
    })

    const snapshot = (await act(async () => first.unmount())) as BrowseSnapshot
    expect(snapshot.sort).toBe('release_date_desc')
    expect(snapshot.scrollY).toBe(320)

    const second = await mountThroughRuntime({
      featureId: 'browse',
      module: createBrowseFeature('1.1.01') as unknown as RawFeatureModule,
      props: { params: {}, search: '?sort=release_date_desc' },
      snapshot,
    })
    await nextFrame()

    expect(scrollTo).toHaveBeenCalledWith(0, 320)
    expect(second.element.querySelector('.browse-page')).not.toBeNull()
  })

  it('writes excluded folders to the SAME shell key, unprefixed (05 §5, CCR-002)', async () => {
    const fetchImpl = createFetch()
    const local = createMemoryStorage()
    const session = createMutableSession({
      token: 'tok-feature',
      activeLibrary: '/media',
      serverUrl: 'https://s1',
    })
    const sessionStore = createMemoryStorage()
    const element = document.createElement('div')
    document.body.appendChild(element)
    let context!: FeatureContext
    const runtime = new FeatureRuntime({
      loader: { load: async () => createBrowseFeature('1.1.01') as unknown as RawFeatureModule },
      createContext: () => {
        context = createFeatureContext({
          featureId: 'browse',
          contractVersion: '1.0.0',
          session,
          storage: { localStorage: local, sessionStorage: sessionStore },
          fetchImpl,
          apiBase: () => 'https://s1/api',
        })
        return context
      },
    })

    await act(async () => {
      await runtime.mount(
        {
          id: 'browse',
          version: '1.1.01',
          kind: 'frontend-feature',
          source: 'builtin',
          entry: 'builtin:browse',
          css: [],
          routes: ['/browse'],
          requires_api: [],
        },
        element,
        { props: { params: {}, search: '' } },
      )
    })
    await flush()
    cleanups.push(async () => {
      await runtime.disposeAll().catch(() => {})
      element.remove()
    })

    const checkbox = element.querySelector<HTMLInputElement>('input[type="checkbox"]')
    expect(checkbox).not.toBeNull()
    await act(async () => {
      checkbox!.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await flush()

    const stored = local.map.get('mediatree_excluded')
    expect(stored).toBeDefined()
    // JSON array of paths — NOT prefixed with `mediatree:browse:`.
    expect(JSON.parse(stored!)).toEqual(['/media/Show A'])
    expect(local.map.has('mediatree:browse:mediatree_excluded')).toBe(false)
    void context
  })
})

// ─── the search race (OBS-1) ────────────────────────────────────────────────

describe('search race protection (OBS-1, fixed in F4a)', () => {
  /**
   * `runtime.searchScrape` is the production path: the home page's scrape-search
   * box calls it, and it runs on `runtime.track()`, which (a) aborts the previous
   * run and (b) drops a stale result by generation even when the transport ignores
   * the abort. Two searches in a row is exactly the OBS-1 situation.
   */
  it('a newer search wins even when the older response resolves last', async () => {
    const slow = deferred<Response>()
    const fast = deferred<Response>()
    let searchCalls = 0
    const fetchImpl = createFetch(url => {
      if (!url.includes('/search-scrape')) return null
      searchCalls += 1
      return (searchCalls === 1 ? slow : fast).promise
    })

    const session = createMutableSession({ token: 't', activeLibrary: '/media', serverUrl: 'https://s1' })
    const ctx = createFeatureContext({
      featureId: 'home',
      session,
      storage: { localStorage: createMemoryStorage(), sessionStorage: createMemoryStorage() },
      fetchImpl,
      apiBase: () => 'https://s1/api',
    })
    const container = document.createElement('div')
    document.body.appendChild(container)
    const runtime = createHomeRuntime(ctx, container)
    cleanups.push(async () => {
      runtime.dispose()
      await ctx.lifetime.dispose()
      container.remove()
    })

    // First search: slow. Second: fast, and it resolves FIRST.
    const first = runtime.searchScrape('ab', 'tmdb_movie', '/media').catch(error => error)
    const second = runtime.searchScrape('abc', 'tmdb_movie', '/media')
    expect(searchCalls).toBe(2)

    await act(async () => {
      fast.resolve(jsonResponse({ results: [{ source: 'tmdb', source_id: '2', title: 'new' }] }))
      await fast.promise
    })
    const secondResult = await second
    expect(secondResult.results).toHaveLength(1)
    expect(secondResult.results[0].title).toBe('new')

    // The slow one lands afterwards and must NOT be returned as a fresh result.
    await act(async () => {
      slow.resolve(jsonResponse({ results: [{ source: 'tmdb', source_id: '1', title: 'stale' }] }))
      await slow.promise.catch(() => {})
    })
    const firstOutcome = await first
    expect(firstOutcome).toBeInstanceOf(DOMException)
    expect((firstOutcome as DOMException).name).toBe('AbortError')
  })

  it('dispose() cancels a search that is still in flight', async () => {
    const pending = deferred<Response>()
    const signals: AbortSignal[] = []
    const fetchImpl = createFetch((url, init) => {
      if (!url.includes('/search-scrape')) return null
      if (init?.signal) signals.push(init.signal)
      return pending.promise
    })

    const session = createMutableSession({ token: 't', activeLibrary: '/media', serverUrl: 'https://s1' })
    const ctx = createFeatureContext({
      featureId: 'home',
      session,
      storage: { localStorage: createMemoryStorage(), sessionStorage: createMemoryStorage() },
      fetchImpl,
      apiBase: () => 'https://s1/api',
    })
    const container = document.createElement('div')
    document.body.appendChild(container)
    const runtime = createHomeRuntime(ctx, container)

    const run = runtime.searchScrape('abc', 'tmdb_movie', '/media').catch(error => error)
    expect(signals.length).toBe(1)
    expect(signals[0].aborted).toBe(false)

    runtime.dispose()
    await act(async () => {
      await ctx.lifetime.dispose()
    })

    // Both the run's own controller and the lifetime's signal fired, so nothing
    // lands on the disposed page (04 §6.3).
    expect(signals[0].aborted).toBe(true)
    const outcome = await run
    expect(outcome).toBeInstanceOf(DOMException)
    container.remove()
  })
})
