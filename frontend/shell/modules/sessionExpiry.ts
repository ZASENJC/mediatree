import { getToken, onSessionExpired, setToken } from '../../sdk/api/session'
import { showToast } from '../toast'
import type { PlaybackSnapshot } from './shell'

interface Playback {
  playbackSnapshot(): PlaybackSnapshot
  subscribePlayback(cb: () => void): () => void
}

/** 会话失效就退出登录。正在放的视频不打断，等它停下来再退出。 */
export function signOutOnExpiry(playback: Playback): () => void {
  let expired = ''
  const settle = () => {
    if (!expired || playback.playbackSnapshot().playing) return
    if (expired === getToken()) setToken('')
    expired = ''
  }
  const stopExpiry = onSessionExpired(token => {
    if (token === expired) return
    expired = token
    if (playback.playbackSnapshot().playing) showToast('登录已过期，视频停下后需要重新登录')
    else settle()
  })
  const stopPlayback = playback.subscribePlayback(settle)
  return () => {
    stopExpiry()
    stopPlayback()
  }
}
