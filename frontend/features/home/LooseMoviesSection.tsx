import { useEffect, useRef } from 'react'
import { LoadFailure } from '../../components/LoadFailure'
import { MovieCard } from '../../components/MovieCard'
import type { Movie } from '../../sdk/api/types'
import { ROOT_FOLDER_TITLE } from '../../sdk/folders'
import type { LooseMovies } from './useLooseMovies'

/** 文件夹之后列出不属于任何文件夹的影片，滚动到底部附近时再取下一批。 */
export function LooseMoviesSection({ loose, heading, hideTitle, onOpen }: {
  loose: LooseMovies
  heading: boolean
  hideTitle?: boolean
  onOpen: (movie: Movie) => void
}) {
  const { movies, hasMore, loading, error, showMore, reload } = loose
  const endRef = useRef<HTMLDivElement>(null)
  const showMoreRef = useRef(showMore)
  showMoreRef.current = showMore

  useEffect(() => {
    const end = endRef.current
    if (!end || loading) return
    const observer = new IntersectionObserver(
      entries => { if (entries.some(entry => entry.isIntersecting)) showMoreRef.current() },
      { rootMargin: '600px' },
    )
    observer.observe(end)
    return () => observer.disconnect()
  }, [hasMore, loading, movies.length])

  if (movies.length === 0 && !error) return null
  return (
    <section className="home-section" aria-label={ROOT_FOLDER_TITLE}>
      {heading && (
        <>
          <div className="home-section-separator" aria-hidden="true" />
          <div className="home-section-header">
            <h2 className="home-section-title">{ROOT_FOLDER_TITLE}</h2>
          </div>
        </>
      )}
      <div className="home-poster-grid media-grid" data-media-grid-motion="feature">
        {movies.map(movie => (
          <MovieCard
            key={movie.id}
            movie={movie}
            onOpen={onOpen}
            onUpdated={reload}
            showBadges={false}
            hideTitle={hideTitle}
          />
        ))}
      </div>
      {error ? <LoadFailure error={error} onRetry={reload} /> : hasMore && <div ref={endRef} className="h-px" />}
    </section>
  )
}

/** 没有文件夹时首页显示什么：影片可能都直接放在媒体库根目录。 */
export function NoFolders({ loose }: { loose: LooseMovies }) {
  if (loose.movies.length > 0 || loose.error) return null
  if (loose.loading) return <p className="animate-pulse py-20 text-center text-lg text-gray-400">加载中...</p>
  return (
    <div className="glass-panel py-20 text-center text-gray-500">
      <p className="mb-2 text-3xl font-light text-white/60">--</p>
      <p className="text-lg text-white/70">未找到媒体文件</p>
      <p className="mt-2 text-sm">请配置 MEDIA_ROOT 或检查浏览页勾选状态</p>
    </div>
  )
}
