import type { RestoreResult } from './api/platform'

let restoring = false

/** 本页正在恢复备份：结果由备份面板显示，不再响应 `database.restored`。 */
export function isRestoringHere(): boolean {
  return restoring
}

/** 成功后标记一直保留，因为页面随后会整个刷新。 */
export async function runRestore(request: () => Promise<RestoreResult>): Promise<RestoreResult> {
  restoring = true
  try {
    return await request()
  } catch (error) {
    restoring = false
    throw error
  }
}
