/**
 * The shell's playback monitor: it decides when playback is "on" and therefore
 * what the **playback lock** pins (`04-hot-swap.md` §6.2).
 *
 * > 播放锁定：播放页面打开期间，播放器功能包，以及它用到的 `extension-ass` /
 * > `extension-vr`、字幕字体 URL，都锁定在当前版本；离开播放页后再切换。
 *
 * Detection is behavioural rather than route-based, for a reason: the player lives
 * *inside* the detail page (`features/detail/Detail.tsx` renders
 * `features/player/VideoPlayer.tsx`), so there is no `/player/:id` route to watch
 * until F6 adds one. What is observable today is the `<video>` element ArtPlayer
 * creates and the `play` / `pause` / `ended` events it emits. Listening at the
 * document level with `capture: true` catches them no matter which React root owns
 * the element — which matters because every feature mounts into its own root.
 *
 * The same events feed the `SafePointGate` as `busy('video')`, so "没有正在播放的
 * 视频" (§6.2) and the lock are always consistent: both are true iff a video is
 * really playing.
 */

import type { PlaybackLock } from './runtime'
import type { SafePointGate } from './safePoint'

/**
 * The subtitle font the ASS renderer falls back to
 * (`extensions/ass/artplayerPluginAss.ts:7`). It is served from the shell's public
 * directory, so "locking the font URL" means keeping this exact path while a
 * playback page is open: a swapped extension must not resolve a different one.
 */
export const SUBTITLE_FONT_URL = '/fonts/SourceHanSansCN-Bold.woff2'

/** Events that mean "a video is being shown". */
const PLAY_EVENTS = ['play', 'playing'] as const
/** Events that mean "the video stopped". */
const STOP_EVENTS = ['pause', 'ended', 'emptied', 'abort', 'error'] as const

export interface PlaybackMonitorOptions {
  playbackLock: PlaybackLock
  safePoint?: SafePointGate
  doc?: Document
  /** The font URL to pin; defaults to {@link SUBTITLE_FONT_URL}. */
  fontUrl?: string
  onChange?: (playing: boolean) => void
}

export interface PlaybackMonitor {
  /** `true` while at least one video is playing, or a manual hold is active. */
  playing(): boolean
  /** The font URL pinned for this playback session. */
  fontUrl(): string
  /** Manual acquire; returns an idempotent release. */
  hold(): () => void
  stop(): void
}

function isVideoTarget(event: Event): boolean {
  const target = event.target as Element | null
  return Boolean(target && typeof target.tagName === 'string' && target.tagName.toUpperCase() === 'VIDEO')
}

export function createPlaybackMonitor(options: PlaybackMonitorOptions): PlaybackMonitor {
  const doc = options.doc ?? (typeof document !== 'undefined' ? document : undefined)
  const fontUrl = options.fontUrl ?? SUBTITLE_FONT_URL
  /** Videos currently playing, keyed by element. */
  const playing = new Set<EventTarget>()
  let manualHolds = 0
  let lockHeld = false
  let stopped = false

  const isActive = () => playing.size > 0 || manualHolds > 0

  const sync = () => {
    const active = isActive()
    if (active === lockHeld) return
    lockHeld = active
    if (active) {
      options.playbackLock.acquire(fontUrl)
      options.safePoint?.markBusy('video')
    } else {
      options.playbackLock.release()
      options.safePoint?.markIdle('video')
    }
    options.onChange?.(active)
  }

  const forget = (target: EventTarget) => {
    playing.delete(target)
    for (const type of STOP_EVENTS) target.removeEventListener(type, onStop)
  }

  // Leaving the page removes a playing video; its `pause` then fires on a detached element
  // and never reaches the document, so stop events are listened for on the element itself.
  const onPlay = (event: Event) => {
    if (!isVideoTarget(event)) return
    const target = event.target as EventTarget
    playing.add(target)
    for (const type of STOP_EVENTS) target.addEventListener(type, onStop)
    sync()
  }

  function onStop(event: Event) {
    forget(event.currentTarget as EventTarget)
    sync()
  }

  for (const type of PLAY_EVENTS) doc?.addEventListener(type, onPlay, true)

  return {
    playing: isActive,
    fontUrl: () => fontUrl,
    hold() {
      if (stopped) return () => {}
      manualHolds += 1
      sync()
      let released = false
      return () => {
        if (released || stopped) return
        released = true
        manualHolds = Math.max(0, manualHolds - 1)
        sync()
      }
    },
    stop() {
      if (stopped) return
      stopped = true
      for (const type of PLAY_EVENTS) doc?.removeEventListener(type, onPlay, true)
      ;[...playing].forEach(forget)
      manualHolds = 0
      sync()
    },
  }
}
