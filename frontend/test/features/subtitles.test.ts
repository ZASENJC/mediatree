import { afterEach, describe, expect, it, vi } from 'vitest'
import { loadSubtitle, offsetVttTimestamps } from '../../features/player/subtitles'
import { errorText } from '../../sdk/api/errors'

const FALLBACK = '字幕加载失败'
const respond = (status: number, body: string, type: string) =>
  vi.stubGlobal('fetch', vi.fn(async () => new Response(body, { status, headers: { 'Content-Type': type } })))
const load = () => loadSubtitle('/api/subtitle/1/1000', new AbortController().signal)

afterEach(() => vi.unstubAllGlobals())

describe('loading subtitles', () => {
  it('hands ASS and VTT over unchanged', async () => {
    for (const [type, body] of [['text/x-ssa', '[Script Info]\n; 字幕'], ['text/vtt', 'WEBVTT\n\n字幕']]) {
      respond(200, body, `${type}; charset=utf-8`)
      const url = await load()
      expect(await (await vi.importActual<typeof import('node:buffer')>('node:buffer')).resolveObjectURL(url)!.text()).toBe(body)
      URL.revokeObjectURL(url)
    }
  })

  it('never treats an error body as a subtitle', async () => {
    const reason = async (status: number, detail?: string) => {
      respond(status, JSON.stringify(detail ? { detail } : {}), 'application/json')
      return errorText(await load().catch((error: unknown) => error), FALLBACK)
    }
    const tooLarge = '字幕超过 128 MB，无法在网页中显示，请用外部播放器观看'
    expect(await reason(413, tooLarge)).toBe(tooLarge)
    expect(await reason(503, '正在处理的字幕过多，请稍后再试')).toBe('正在处理的字幕过多，请稍后再试')
    expect(await reason(404, 'Not Found')).toBe(FALLBACK)
    expect(await reason(404)).toBe(FALLBACK)
  })
})

describe('shifting subtitles to a transcoded start', () => {
  it('moves cues with and without an hour field', () => {
    const vtt = 'WEBVTT\n\n00:31.500 --> 00:33.000\n甲\n\n01:00:31.500 --> 01:00:33.000 align:start\n乙\n'
    expect(offsetVttTimestamps(vtt, 30)).toBe(
      'WEBVTT\n\n00:00:01.500 --> 00:00:03.000\n甲\n\n01:00:01.500 --> 01:00:03.000 align:start\n乙\n',
    )
  })

  it('clamps cues that ended before the start, and leaves the text alone at zero', () => {
    expect(offsetVttTimestamps('00:01.000 --> 00:02.000', 30)).toBe('00:00:00.000 --> 00:00:00.000')
    expect(offsetVttTimestamps('00:01.000 --> 00:02.000', 0)).toBe('00:01.000 --> 00:02.000')
  })
})
