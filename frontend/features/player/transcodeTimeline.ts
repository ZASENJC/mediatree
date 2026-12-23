export interface TranscodeSource {
  /** 当前转码流从影片的第几秒开始；直连时为 null。 */
  start(): number | null
  /** 整部影片的时长，还不知道时为 0。 */
  duration(): number
  /** 从影片的这一秒重新转码。 */
  restart(time: number): void
}

const RESTART_DELAY_MS = 250

const native = (name: 'currentTime' | 'duration' | 'buffered' | 'seekable') =>
  Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, name)!

/**
 * 转码流从 0 秒算起，时长边转边涨；而 ArtPlayer 和 libass 都直接读 `<video>` 的时间。
 * 在这个元素上换成整部影片的时间，它们就不必区分直连与转码。返回撤销函数。
 */
export function mapTranscodeTimeline(video: HTMLVideoElement, source: TranscodeSource): () => void {
  const time = native('currentTime')
  const read = {
    duration: native('duration').get!,
    buffered: native('buffered').get!,
    seekable: native('seekable').get!,
  }
  let pending: number | null = null
  let timer = 0

  const seek = (target: number) => {
    window.clearTimeout(timer)
    pending = null
    const start = source.start()
    if (start === null) return time.set!.call(video, target)
    const ranges = read.seekable.call(video) as TimeRanges
    for (let i = 0; i < ranges.length; i += 1) {
      const inside = target - start >= ranges.start(i) && target - start <= ranges.end(i)
      // Chrome 对不能跳转的流给出 [0, 0]。
      if (inside && ranges.end(i) > ranges.start(i)) return time.set!.call(video, target - start)
    }
    // 拖动进度条时会连续赋值，停下来才重新转码。
    pending = target
    timer = window.setTimeout(() => {
      pending = null
      source.restart(target)
    }, RESTART_DELAY_MS)
  }

  Object.defineProperties(video, {
    currentTime: {
      configurable: true,
      get: () => pending ?? (source.start() ?? 0) + time.get!.call(video),
      set: seek,
    },
    duration: {
      configurable: true,
      get: () => (source.start() !== null && source.duration()) || read.duration.call(video),
    },
    buffered: {
      configurable: true,
      get: () => {
        const ranges = read.buffered.call(video) as TimeRanges
        const start = source.start() ?? 0
        return { length: ranges.length, start: (i: number) => start + ranges.start(i), end: (i: number) => start + ranges.end(i) }
      },
    },
  })

  return () => {
    window.clearTimeout(timer)
    for (const name of ['currentTime', 'duration', 'buffered']) Reflect.deleteProperty(video, name)
  }
}
