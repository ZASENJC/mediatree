import type Artplayer from 'artplayer'
import type { Setting } from 'artplayer'
import { apiErrorFrom, errorText, isAbortError } from '../../sdk/api/errors'

/** 记下播放器会改动的页面样式，返回恢复函数；别的功能设置的值不能被抹掉。 */
export function rememberPageLock(): () => void {
  const elements = [document.body, document.documentElement]
  const saved = elements.map(element => ({
    overflow: element.style.overflow,
    touchAction: element.style.touchAction,
  }))
  return () => {
    elements.forEach((element, index) => {
      element.classList.remove('artplayer-fullscreen-web', 'art-fullscreen-web')
      element.style.overflow = saved[index].overflow
      element.style.touchAction = saved[index].touchAction
    })
  }
}

/** ArtPlayer 每次更新菜单项都会跳回第一层，这里让正在看子菜单的用户留在原处。 */
export function updateSetting(art: Artplayer, item: Setting) {
  const menu = art.setting as unknown as { active: Setting[]; option: Setting[]; render(panel: Setting[]): void }
  const submenu = () => art.setting.find(item.name ?? '')?.selector as Setting[] | undefined
  const open = menu.active
  const inside = open === submenu()
  art.setting.update(item)
  const panel = inside ? submenu() : open
  if (panel && open !== menu.option) menu.render(panel)
}

/** 换播放地址。ArtPlayer 自带的 `switchUrl` 加载后会跳回 0 秒，盖掉要恢复的位置。 */
export function switchSource(art: Artplayer, url: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const { playbackRate } = art
    const loaded = () => {
      art.off('video:error', failed)
      art.video.playbackRate = playbackRate
      resolve()
    }
    const failed = () => {
      art.off('video:canplay', loaded)
      reject(new Error('视频加载失败'))
    }
    art.once('video:canplay', loaded)
    art.once('video:error', failed)
    art.pause()
    art.url = url
  })
}

export async function copyText(text: string): Promise<void> {
  if (navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text)
    return
  }
  const textarea = document.createElement('textarea')
  textarea.value = text
  textarea.style.position = 'fixed'
  textarea.style.opacity = '0'
  document.body.appendChild(textarea)
  try {
    textarea.focus()
    textarea.select()
    document.execCommand('copy')
  } finally {
    textarea.remove()
  }
}

/**
 * `<video>` 只报"播放失败"，分不清是解码问题还是服务器没给数据。
 * 取一个字节看服务器怎么说；返回空串表示服务器正常。
 */
export async function playbackFailure(src: string, signal: AbortSignal): Promise<string> {
  const request = new AbortController()
  const abort = () => request.abort()
  signal.addEventListener('abort', abort, { once: true })
  try {
    const res = await fetch(src, { headers: { Range: 'bytes=0-0' }, signal: request.signal, cache: 'no-store' })
    if (res.ok) return ''
    if (res.status === 404) return '找不到视频文件，可能已被移动或媒体文件夹没有挂载'
    return errorText(await apiErrorFrom(res))
  } catch (error) {
    if (isAbortError(error)) throw error
    return errorText(error)
  } finally {
    signal.removeEventListener('abort', abort)
    request.abort()
  }
}

/**
 * ArtPlayer 5.4 在首次 loadedmetadata 时给 document 挂全屏监听，销毁时不移除，
 * 整个播放器会因此留在内存里。在它注册的那一刻记下来，返回的函数负责移除。
 */
export function trackFullscreenListeners(art: Artplayer): () => void {
  const added: Array<[string, EventListenerOrEventListenerObject]> = []
  art.template.$player.addEventListener('loadedmetadata', () => {
    const original = document.addEventListener
    document.addEventListener = (type: string, listener: EventListenerOrEventListenerObject, options?: boolean | AddEventListenerOptions) => {
      if (/fullscreen(change|error)$/i.test(type)) added.push([type, listener])
      original.call(document, type, listener, options)
    }
    window.setTimeout(() => { document.addEventListener = original }, 0)
  }, { capture: true, once: true })
  return () => added.forEach(([type, listener]) => document.removeEventListener(type, listener))
}
