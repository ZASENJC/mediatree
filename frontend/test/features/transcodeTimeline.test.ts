import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mapTranscodeTimeline } from '../../features/player/transcodeTimeline'

const ranges = (...list: [number, number][]) => ({ length: list.length, start: (i: number) => list[i][0], end: (i: number) => list[i][1] })

class FakeMedia {
  stream = { time: 5, duration: 12, buffered: ranges([0, 12]), seekable: ranges([0, 0]) }
  get currentTime() { return this.stream.time }
  set currentTime(value: number) { this.stream.time = value }
  get duration() { return this.stream.duration }
  get buffered() { return this.stream.buffered }
  get seekable() { return this.stream.seekable }
}

function setup(start: number | null) {
  const media = new FakeMedia()
  const source = { from: start, total: 1200, restart: vi.fn() }
  const restore = mapTranscodeTimeline(media as unknown as HTMLVideoElement, {
    start: () => source.from, duration: () => source.total, restart: source.restart,
  })
  return { media, source, restore }
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.stubGlobal('HTMLMediaElement', FakeMedia)
  vi.stubGlobal('window', globalThis)
})
afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('transcode timeline', () => {
  it('shows positions within the whole movie while transcoding', () => {
    const { media, source } = setup(600)
    expect([media.currentTime, media.duration, media.buffered.end(0)]).toEqual([605, 1200, 612])
    source.total = 0
    expect(media.duration).toBe(12)
  })

  it('restarts once after dragging stops, and shows the target meanwhile', () => {
    const { media, source } = setup(600)
    media.currentTime = 100
    media.currentTime = 300
    expect(media.currentTime).toBe(300)
    vi.runAllTimers()
    expect(source.restart.mock.calls).toEqual([[300]])
    expect(media.stream.time).toBe(5)
  })

  it('seeks in place when the browser can', () => {
    const { media, source } = setup(600)
    media.stream.seekable = ranges([0, 12])
    media.currentTime = 610
    vi.runAllTimers()
    expect(media.stream.time).toBe(10)
    expect(source.restart).not.toHaveBeenCalled()
  })

  it('leaves direct playback alone, and undoes itself', () => {
    const { media, source, restore } = setup(null)
    media.currentTime = 7
    expect([media.stream.time, media.currentTime, media.duration]).toEqual([7, 7, 12])
    source.from = 600
    media.currentTime = 1
    restore()
    vi.runAllTimers()
    expect(source.restart).not.toHaveBeenCalled()
    expect(media.currentTime).toBe(7)
  })
})
