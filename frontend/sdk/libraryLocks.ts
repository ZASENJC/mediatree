import type { MediaRoot } from './api/types'
import { getActiveLibrary } from './api/session'

/** 输过密码的媒体库，记到页面刷新为止。 */
const unlocked = new Set<string>()

export function unlockLibrary(path: string) {
  unlocked.add(path)
}

/** 正在使用的媒体库，切换过去时已经输过密码。 */
export function isLibraryOpen(library: MediaRoot): boolean {
  return !library.locked || library.path === getActiveLibrary() || unlocked.has(library.path)
}
