// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { buildAssFontConfig } from '../../features/player/subtitles'
import { FontsPanel } from '../../features/settings/FontsPanel'
import { api, type SubtitleFont } from '../../sdk/api'
import { ApiError } from '../../sdk/api/errors'
import { onSubtitleFontsChanged } from '../../sdk/subtitleFonts'

const song: SubtitleFont = { name: 'song.ttf', size: 2048, family: '方正宋刻' }
const system: SubtitleFont = { name: 'system/wqy-microhei.ttc', size: 4096, family: 'WenQuanYi Micro Hei' }

let root: Root
let element: HTMLElement
let stored: SubtitleFont[]
let changed: ReturnType<typeof vi.fn>
let stop: () => void
beforeEach(async () => {
  stored = [song, system]
  vi.spyOn(api, 'subtitleFonts').mockImplementation(async () => ({ fonts: stored }))
  changed = vi.fn()
  stop = onSubtitleFontsChanged(changed)
  element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
  await act(async () => root.render(createElement(FontsPanel)))
})
afterEach(async () => {
  await act(async () => root.unmount())
  element.remove()
  stop()
  vi.restoreAllMocks()
})

const pick = (name: string) => act(async () => {
  const input = element.querySelector('input')!
  Object.defineProperty(input, 'files', { configurable: true, value: [new File(['x'], name)] })
  input.dispatchEvent(new Event('change', { bubbles: true }))
})
const remove = () => act(async () => element.querySelector('button')!.click())
const status = () => element.querySelector('[role=status]')?.textContent

describe('字幕字体', () => {
  it('上传的可以删除，系统自带的只列出', () => {
    expect([...element.querySelectorAll('button')].map(button => button.getAttribute('aria-label'))).toEqual(['删除 方正宋刻'])
    expect(element.querySelector('details')!.textContent).toContain('WenQuanYi Micro Hei')
    expect(element.textContent).toContain('.ttf、.otf、.ttc、.woff、.woff2，单个文件不超过 128 MB')
  })

  it('上传后立刻列出，并通知播放器', async () => {
    const upload = vi.spyOn(api, 'uploadFont').mockImplementation(async file => {
      stored = [...stored, { name: file.name, size: 1, family: '新字体' }]
      return { ok: true, name: file.name, family: '新字体' }
    })
    await pick('New.OTF')
    expect(upload).toHaveBeenCalledOnce()
    expect(status()).toBe('已上传“新字体”')
    expect(element.querySelector('ul')!.textContent).toContain('New.OTF')
    expect(changed).toHaveBeenCalledOnce()
  })

  it('格式不对时不上传；同名文件先问是否替换', async () => {
    const upload = vi.spyOn(api, 'uploadFont')
    await pick('song.zip')
    expect(status()).toBe('上传失败：只支持 .ttf、.otf、.ttc、.woff、.woff2 格式的字体')
    const ask = vi.spyOn(window, 'confirm').mockReturnValue(false)
    await pick('song.ttf')
    expect(ask).toHaveBeenCalledWith('已经有“song.ttf”，要用新文件替换吗？')
    expect(upload).not.toHaveBeenCalled()
  })

  it('出错时写明后端给的原因', async () => {
    vi.spyOn(api, 'uploadFont').mockRejectedValue(new ApiError('文件内容不是有效的字体', { status: 400 }))
    await pick('bad.ttf')
    expect(status()).toBe('上传失败：文件内容不是有效的字体')
    expect(changed).not.toHaveBeenCalled()
  })

  it('删除前确认', async () => {
    const request = vi.spyOn(api, 'deleteFont').mockImplementation(async () => {
      stored = [system]
      return { ok: true }
    })
    const ask = vi.spyOn(window, 'confirm').mockReturnValue(false)
    await remove()
    expect(request).not.toHaveBeenCalled()
    ask.mockReturnValue(true)
    await remove()
    expect(request).toHaveBeenCalledWith('song.ttf')
    expect(element.textContent).toContain('还没有上传字体')
    expect(changed).toHaveBeenCalledOnce()
  })
})

it('同名字体被替换后换一个地址，不用浏览器缓存的旧文件', () => {
  const url = (size: number) => buildAssFontConfig([{ ...song, size }]).availableFonts['方正宋刻']
  expect(url(2048)).toContain('/api/subtitle-fonts/song.ttf')
  expect(url(2048)).not.toBe(url(4096))
})
