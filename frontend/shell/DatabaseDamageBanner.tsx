import { useEffect, useSyncExternalStore } from 'react'
import { api } from '../sdk/api'
import { isDatabaseDamaged, onDatabaseDamage, setDatabaseDamaged } from '../sdk/databaseDamage'

const RECHECK_MS = 5000

/** 数据库损坏时的提示。打开页面时查一次；损坏期间反复查，恢复后自己消失。 */
export function DatabaseDamageBanner({ onRestore }: { onRestore: () => void }) {
  const damaged = useSyncExternalStore(onDatabaseDamage, isDatabaseDamaged)

  useEffect(() => {
    // 损坏由 `request()` 记下；其他失败说明不了数据库好没好。
    const check = () => void api.health().then(() => setDatabaseDamaged(false), () => {})
    check()
    if (!damaged) return
    const timer = window.setInterval(check, RECHECK_MS)
    return () => window.clearInterval(timer)
  }, [damaged])

  if (!damaged) return null
  return (
    <div
      role="alert"
      className="mx-3 mt-2 flex items-center justify-between gap-3 rounded-2xl border border-red-300/40 bg-red-700 px-4 py-2.5 text-white shadow-glass sm:mx-auto sm:w-full sm:max-w-3xl"
    >
      <div className="min-w-0">
        <p className="text-sm font-semibold">数据库已损坏</p>
        <p className="mt-0.5 text-xs text-white/85">影片列表和观看记录暂时读不出来，用备份恢复后就能继续使用。</p>
      </div>
      <button
        type="button"
        onClick={onRestore}
        className="shrink-0 rounded-full bg-white px-4 py-1.5 text-sm font-medium text-red-700 transition-colors hover:bg-white/90"
      >
        去恢复
      </button>
    </div>
  )
}
