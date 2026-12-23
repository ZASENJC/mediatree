import { expect, test, type Page } from '@playwright/test'
import { findMovie } from './helpers'

/** 在页面脚本运行前接管这些全局函数，数一数还有多少没释放。 */
async function countResources(page: Page) {
  await page.addInitScript(() => {
    const live = { intervals: new Set<number>(), timeouts: new Set<number>(), workers: 0, listeners: [] as string[], contexts: new Set<WebGLRenderingContext>(), blobs: new Set<string>() }
    const { setInterval, clearInterval, setTimeout, clearTimeout } = window
    window.setTimeout = ((fn: () => void, delay?: number, ...args: []) => {
      const id = setTimeout(() => {
        live.timeouts.delete(id)
        fn(...args)
      }, delay) as unknown as number
      live.timeouts.add(id)
      return id
    }) as typeof window.setTimeout
    window.clearTimeout = id => {
      live.timeouts.delete(id as unknown as number)
      clearTimeout(id)
    }
    window.setInterval = ((...args: Parameters<typeof setInterval>) => {
      const id = setInterval(...args) as unknown as number
      live.intervals.add(id)
      return id
    }) as typeof window.setInterval
    window.clearInterval = id => {
      live.intervals.delete(id as unknown as number)
      clearInterval(id)
    }
    const NativeWorker = window.Worker
    window.Worker = class extends NativeWorker {
      private running = true
      constructor(url: string | URL, options?: WorkerOptions) {
        super(url, options)
        live.workers += 1
      }
      terminate() {
        if (this.running) live.workers -= 1
        this.running = false
        super.terminate()
      }
    }
    for (const target of [window, document] as EventTarget[]) {
      const { addEventListener, removeEventListener } = target
      const added = new Set<string>()
      const ids = new WeakMap<object, number>()
      let next = 0
      const key = (type: string, fn: object, options: unknown) => {
        if (!ids.has(fn)) ids.set(fn, ++next)
        const capture = typeof options === 'boolean' ? options : Boolean((options as AddEventListenerOptions | undefined)?.capture)
        return `${type}|${ids.get(fn)}|${capture}`
      }
      const forget = (id: string) => { if (added.delete(id)) live.listeners.splice(live.listeners.indexOf(id.split('|')[0]), 1) }
      target.addEventListener = function (type: string, fn: EventListenerOrEventListenerObject | null, options?: AddEventListenerOptions | boolean) {
        if (fn) {
          const id = key(type, fn, options)
          if (!added.has(id)) { added.add(id); live.listeners.push(type) }
          if (typeof options === 'object') {
            options.signal?.addEventListener('abort', () => forget(id))
            if (options.once) addEventListener.call(target, type, () => forget(id), options)
          }
        }
        addEventListener.call(target, type, fn, options)
      }
      target.removeEventListener = function (type: string, fn: EventListenerOrEventListenerObject | null, options?: EventListenerOptions | boolean) {
        if (fn) forget(key(type, fn, options))
        removeEventListener.call(target, type, fn, options)
      }
    }
    const { getContext } = HTMLCanvasElement.prototype
    HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, type: string, ...rest: unknown[]) {
      const context = (getContext as (...args: unknown[]) => RenderingContext | null).call(this, type, ...rest)
      if (type.startsWith('webgl') && context) live.contexts.add(context as WebGLRenderingContext)
      return context
    } as typeof getContext
    const { createObjectURL, revokeObjectURL } = URL
    URL.createObjectURL = blob => {
      const url = createObjectURL.call(URL, blob)
      live.blobs.add(url)
      return url
    }
    URL.revokeObjectURL = url => {
      live.blobs.delete(url)
      revokeObjectURL.call(URL, url)
    }
    Object.assign(window, {
      liveResources: () => ({
        intervals: live.intervals.size,
        timeouts: live.timeouts.size,
        workers: live.workers,
        listeners: [...live.listeners].sort().join(' '),
        webgl: [...live.contexts].filter(context => !context.isContextLost()).length,
        blobs: live.blobs.size,
        players: document.querySelectorAll('.art-video-player, video').length,
      }),
    })
  })
}

const resources = (page: Page) =>
  page.evaluate(() => (window as unknown as { liveResources(): Record<string, number | string> }).liveResources())

test('离开播放页后，定时器、监听、字幕线程、WebGL 都已释放', async ({ page }) => {
  // 软件渲染 VR 画面很慢。
  test.setTimeout(300_000)
  await countResources(page)
  await page.goto('/browse')
  // 这部影片带外挂 ASS 字幕，会启动 libass 线程。
  const movie = await findMovie(page, '单视频.mkv')
  const root = movie.media_root
  await page.goto(`/browse?${new URLSearchParams({ media_root: root, folder: '单视频目录' })}`)
  const card = page.locator('.browse-page .media-grid-card').first()
  await expect(card.locator('img')).toBeAttached()

  const visit = async () => {
    await card.click()
    await expect(page.locator('video.art-video')).toBeAttached()
    await expect.poll(async () => (await resources(page)).workers, { timeout: 60_000 }).toBeGreaterThan(0)
    await page.locator('.art-video-player').hover()
    await page.locator('.art-control-setting').click()
    // `click()` 在菜单动画没停时会滚动页面重试，鼠标离开播放器，菜单就收起了。
    await page.locator('.art-settings').getByText('VR', { exact: true }).dispatchEvent('click')
    await page.locator('.art-settings .art-setting-item-left-text').getByText('360°', { exact: true }).dispatchEvent('click')
    await expect.poll(async () => (await resources(page)).webgl, { timeout: 60_000 }).toBeGreaterThan(0)
    await page.goBack()
    await expect(card.locator('img')).toBeAttached()
  }

  // 第一次访问会留下一次性的懒加载状态，从第二次起必须完全持平。
  await visit()
  await expect.poll(() => resources(page)).toMatchObject({ workers: 0, webgl: 0, players: 0, blobs: 0 })
  await page.waitForTimeout(1500)
  const first = await resources(page)
  for (let round = 0; round < 2; round += 1) {
    await visit()
    await expect.poll(() => resources(page), { timeout: 10_000 }).toEqual(first)
  }
})
