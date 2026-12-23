import { useState } from 'react'
import { clearCache } from '../../sdk/api'
import type { RestoreResult } from '../../sdk/api/platform'
import { runRestore } from '../../sdk/restore'
import { btnPrimary } from './settingsUi'

/** 恢复成功后页面要刷新；有要说明的事时先留住，由用户看完再刷新。 */
export function useRestore() {
  const [waiting, setWaiting] = useState(false)

  const restore = async (request: () => Promise<RestoreResult>): Promise<string> => {
    const { orphan_count: orphans = 0, notice } = await runRestore(request)
    clearCache()
    if (notice) {
      setWaiting(true)
      return `恢复成功。${notice.replace(/。?$/, '。')}`
    }
    if (orphans > 0) {
      setWaiting(true)
      return `恢复成功。其中 ${orphans} 条标签、观看记录或分类找不到对应的影片，已原样保留，不影响使用。`
    }
    window.setTimeout(() => window.location.reload(), 800)
    return '恢复成功，即将刷新页面...'
  }

  const reloadButton = waiting && (
    <button type="button" onClick={() => window.location.reload()} className={btnPrimary + " mt-3"}>知道了，刷新页面</button>
  )
  return { restore, waiting, reloadButton }
}
