import type Artplayer from 'artplayer'
import type SubtitlesOctopus from '@jellyfin/libass-wasm'
import type { SubtitlesOctopusOptions } from '@jellyfin/libass-wasm'
import workerUrl from '@jellyfin/libass-wasm/dist/js/subtitles-octopus-worker.js?url'
import wasmUrl from '@jellyfin/libass-wasm/dist/js/subtitles-octopus-worker.wasm?url'
import fallbackFontUrl from '@jellyfin/libass-wasm/dist/js/default.woff2?url'

const bundledCjkFallbackFontUrl = '/fonts/SourceHanSansCN-Bold.woff2'

type ArtplayerPlugin = (art: Artplayer) => Promise<{
  name: string
  instance: SubtitlesOctopus | null
  setVisible: (visible: boolean) => void
  switch: (subtitleUrl: string, nextOptions?: Partial<AssPluginOptions>) => Promise<void>
  clear: () => void
  destroy: () => void
}>

interface AssPluginOptions extends Omit<SubtitlesOctopusOptions, 'video' | 'workerUrl' | 'fallbackFont'> {
  fallbackFont?: string
}

function toAbsoluteUrl(url: string): string {
  if (/^(https?:)?\/\//i.test(url) || url.startsWith('blob:') || url.startsWith('data:')) return url
  return new URL(url, document.baseURI).toString()
}

async function createWorkerUrl(signal: AbortSignal): Promise<string> {
  const response = await fetch(workerUrl, { signal })
  if (!response.ok) throw new Error(`字幕组件加载失败（HTTP ${response.status}）`)
  const workerScript = await response.text()
  const patched = workerScript.replace(
    /wasmBinaryFile\s*=\s*"(subtitles-octopus-worker\.wasm)"/g,
    `wasmBinaryFile = "${toAbsoluteUrl(wasmUrl)}"`,
  )
  return URL.createObjectURL(new Blob([patched], { type: 'text/javascript' }))
}

export default function artplayerPluginAss(options: AssPluginOptions): ArtplayerPlugin {
  return async (art) => {
    let current: SubtitlesOctopus | null = null
    let objectWorkerUrl: Promise<string> | null = null
    const lifetime = new AbortController()
    let destroyed = false
    let visible = true
    let switchSeq = 0

    const setVisible = (nextVisible: boolean) => {
      visible = Boolean(nextVisible)
      if (!destroyed && current?.canvasParent) {
        current.canvasParent.style.display = visible ? 'block' : 'none'
      }
    }

    const disposeCurrent = () => {
      if (!current) return
      const instance = current
      current = null
      try { instance.freeTrack() } catch (err) { console.warn('ASS subtitle freeTrack failed', err) }
      try { instance.dispose() } catch (err) { console.warn('ASS subtitle dispose failed', err) }
      try { instance.canvasParent?.remove() } catch {}
    }

    const loadWorkerUrl = () => {
      objectWorkerUrl ??= createWorkerUrl(lifetime.signal).catch(err => {
        // 失败不缓存，下次切换字幕时重试。
        objectWorkerUrl = null
        throw err
      })
      return objectWorkerUrl
    }

    const switchTrack = async (subtitleUrl: string, nextOptions: Partial<AssPluginOptions> = {}) => {
      const seq = ++switchSeq
      disposeCurrent()
      if (destroyed || !subtitleUrl) return
      try {
        const [{ default: Octopus }, workerObjectUrl] = await Promise.all([
          import('@jellyfin/libass-wasm'),
          loadWorkerUrl(),
        ])
        if (destroyed || seq !== switchSeq) return
        const mergedOptions = { ...options, ...nextOptions }
        const instance = new Octopus({
          renderMode: 'wasm-blend',
          targetFps: 30,
          ...mergedOptions,
          subUrl: subtitleUrl,
          workerUrl: workerObjectUrl,
          fallbackFont: toAbsoluteUrl(mergedOptions.fallbackFont || bundledCjkFallbackFontUrl || fallbackFontUrl),
          video: art.template.$video,
        })

        instance.canvasParent.className = 'artplayer-plugin-ass'
        instance.canvasParent.style.cssText = [
          'position:absolute',
          'inset:0',
          'width:100%',
          'height:100%',
          'user-select:none',
          'pointer-events:none',
          'z-index:20',
          `display:${visible ? 'block' : 'none'}`,
        ].join(';')

        if (destroyed || seq !== switchSeq) {
          try { instance.dispose() } catch {}
          try { instance.canvasParent?.remove() } catch {}
          return
        }
        current = instance
      } catch (err) {
        if (destroyed) return
        console.error('ASS subtitle switch failed', err)
        throw err
      }
    }

    const clear = () => {
      switchSeq += 1
      disposeCurrent()
    }

    const destroy = () => {
      if (destroyed) return
      destroyed = true
      clear()
      lifetime.abort()
      objectWorkerUrl?.then(url => URL.revokeObjectURL(url), () => {})
      art.off('artplayer-plugin-ass:switch', onSwitch)
      art.off('artplayer-plugin-ass:clear', onClear)
      art.off('artplayer-plugin-ass:visible', onVisible)
      art.off('artplayer-plugin-ass:destroy', destroy)
      art.off('subtitleOffset', onOffset)
      art.off('destroy', destroy)
    }

    const onSwitch = (subtitleUrl: unknown, nextOptions?: unknown) => {
      switchTrack(String(subtitleUrl || ''), (nextOptions || {}) as Partial<AssPluginOptions>).catch(() => {})
    }
    const onClear = () => clear()
    const onVisible = (nextVisible: unknown) => setVisible(Boolean(nextVisible))
    const onOffset = (offset: unknown) => {
      if (!destroyed && current) current.timeOffset = Number(offset || 0)
    }

    art.on('artplayer-plugin-ass:switch', onSwitch)
    art.on('artplayer-plugin-ass:clear', onClear)
    art.on('artplayer-plugin-ass:visible', onVisible)
    art.on('artplayer-plugin-ass:destroy', destroy)
    art.on('subtitleOffset', onOffset)
    art.on('destroy', destroy)

    if (options.subUrl) {
      switchTrack(String(options.subUrl)).catch(() => {})
    }

    return {
      name: 'artplayerPluginAss',
      get instance() {
        return current
      },
      setVisible,
      switch: switchTrack,
      clear,
      destroy,
    }
  }
}
