let damaged = false
const listeners = new Set<() => void>()

/** 服务器的影片数据库是否已损坏。任何接口报 `database_damaged` 时为真，健康检查正常后恢复。 */
export function isDatabaseDamaged(): boolean {
  return damaged
}

export function setDatabaseDamaged(next: boolean) {
  if (damaged === next) return
  damaged = next
  listeners.forEach(listener => listener())
}

export function onDatabaseDamage(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}
