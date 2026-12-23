import { useCallback, useEffect, useRef, useState } from 'react'
import { isUnsupported } from '../../sdk/api/errors'
import type { Movie } from '../../sdk/api/types'
import { ROOT_FOLDER } from '../../sdk/folders'
import type { HomeApi } from './homeApi'
import { isAbortError, type HomeRuntime, type HomeSort } from './runtime'

const BATCH = 60
/** 随机排序每次请求的次序都不同，不能分页：一次取回，分批显示。 */
const ALL = 100_000
const SHOWN_KEY = 'home_loose_shown'
/** 回到首页时一次最多重新渲染这么多张。 */
const MAX_RESTORED = 600

export interface LooseMovies {
  movies: Movie[]
  hasMore: boolean
  loading: boolean
  error: unknown
  /** Python 后端没有这个接口，影片只能从“.”文件夹进去。 */
  unsupported: boolean
  showMore: () => void
  reload: () => void
  /** 离开首页前调用，回来时能滚动到原来的位置。 */
  rememberShown: () => void
}

/** 直接放在媒体库根目录、不属于任何文件夹的影片（DIFF-122）。 */
export function useLooseMovies(runtime: HomeRuntime, api: HomeApi, sort: HomeSort): LooseMovies {
  const [page, setPage] = useState<{ movies: Movie[]; total: number }>({ movies: [], total: 0 })
  const [shown, setShown] = useState(() => Math.min(Number(runtime.ctx.storage.session.get(SHOWN_KEY)) || BATCH, MAX_RESTORED))
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<unknown>(null)
  const [unsupported, setUnsupported] = useState(false)
  const shownRef = useRef(shown)
  shownRef.current = shown

  const fetchPage = useCallback((offset: number, limit: number) => {
    if (runtime.excluded().has(ROOT_FOLDER)) {
      setLoading(false)
      return Promise.resolve()
    }
    setLoading(true)
    return runtime
      .track('loose-movies', signal =>
        api.looseMovies({ sort, offset, limit: sort === 'random' ? ALL : limit }, signal))
      .then(next => {
        setPage(previous => {
          if (offset === 0) return next
          const known = new Set(previous.movies.map(movie => movie.id))
          const added = next.movies.filter(movie => !known.has(movie.id))
          return { movies: [...previous.movies, ...added], total: next.total }
        })
        setError(null)
        setLoading(false)
      })
      .catch(failure => {
        if (isAbortError(failure) || runtime.disposed) return
        setUnsupported(isUnsupported(failure))
        setError(isUnsupported(failure) ? null : failure)
        setLoading(false)
      })
  }, [runtime, api, sort])

  const reload = useCallback(() => {
    runtime.clearCache()
    void fetchPage(0, shownRef.current)
  }, [runtime, fetchPage])

  const isFirstSort = useRef(true)
  useEffect(() => {
    const returning = isFirstSort.current && shownRef.current > BATCH
    if (!isFirstSort.current) setShown(BATCH)
    isFirstSort.current = false
    void fetchPage(0, returning ? shownRef.current : BATCH).then(() => {
      // 页面要等这一批渲染出来才够长。
      if (returning && !runtime.disposed) runtime.restoreScroll()
    })
  }, [runtime, fetchPage])

  const showMore = () => {
    if (loading) return
    const next = shown + BATCH
    setShown(next)
    if (page.movies.length < Math.min(next, page.total)) void fetchPage(page.movies.length, BATCH)
  }

  return {
    movies: page.movies.slice(0, shown),
    hasMore: page.total > shown,
    loading,
    error,
    unsupported,
    showMore,
    reload,
    rememberShown: () => runtime.ctx.storage.session.set(SHOWN_KEY, String(shown)),
  }
}
