import { useEffect, type Dispatch, type SetStateAction } from 'react'
import type { FolderNode } from '../../sdk/api/types'
import type { HomeRuntime } from './runtime'

const RETRY_MS = [2000, 5000, 15_000]

const coverOf = (node: FolderNode) => node.random_cover || node.cover || ''
const isRemote = (node: FolderNode) => /^https?:/.test(coverOf(node))
const keyOf = (node: FolderNode) => `${node.media_root}\n${node.path}`

/**
 * 刮削时先写来源网站的图片地址，稍后才缓存到本地。离线或网站屏蔽外链时远程图看不到，
 * 所以隔一会儿重取，换成本地的图。只换这些目录：其他目录每次返回的随机封面都不同。
 */
export function useCachedCovers(runtime: HomeRuntime, tree: FolderNode[], setTree: Dispatch<SetStateAction<FolderNode[]>>) {
  const remote = tree.filter(isRemote).map(node => `${keyOf(node)}\n${coverOf(node)}`).join('\n')

  useEffect(() => {
    if (!remote) return
    let stopped = false
    let timer: ReturnType<typeof runtime.timers.setTimeout> | undefined
    const schedule = (attempt: number) => {
      if (stopped || attempt >= RETRY_MS.length) return
      timer = runtime.timers.setTimeout(async () => {
        const data = await runtime.track('cached-covers', signal => runtime.api.folders(signal, false)).catch(() => null)
        if (stopped) return
        const cached = new Map(data?.tree.filter(node => !isRemote(node)).map(node => [keyOf(node), node]))
        if (cached.size > 0) {
          runtime.clearCache()
          setTree(prev => prev.map(node => (isRemote(node) && cached.get(keyOf(node))) || node))
        }
        schedule(attempt + 1)
      }, RETRY_MS[attempt])
    }
    schedule(0)
    return () => {
      stopped = true
      runtime.timers.clearTimeout(timer)
    }
  }, [runtime, remote, setTree])
}
