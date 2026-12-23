const CHANGED = 'mediatree:subtitle-fonts'

/** 设置抽屉盖在页面上，下面可能正开着播放器：字体增删后让它重新取列表。 */
export const notifySubtitleFontsChanged = () => window.dispatchEvent(new Event(CHANGED))

export function onSubtitleFontsChanged(listener: () => void): () => void {
  window.addEventListener(CHANGED, listener)
  return () => window.removeEventListener(CHANGED, listener)
}
