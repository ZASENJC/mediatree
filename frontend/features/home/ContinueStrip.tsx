import { useRef, type CSSProperties } from 'react'
import type { Movie } from '../../sdk/api/types'
import { CardLink } from '../../components/CardLink'
import type { HomeApi } from './homeApi'
import {
  getHomeContinueCoverSrc,
  getHomeContinueSubtitle,
  getHomeContinueTitle,
  HOME_OPENING_MAX_ITEMS,
} from './homeCards'

export function ContinueStrip({ recentMovies, api, onOpen }: {
  recentMovies: Movie[]
  api: HomeApi
  onOpen: (movieId: number) => void
}) {
  const stripRef = useRef<HTMLDivElement>(null)
  const scroll = (direction: -1 | 1) => {
    const el = stripRef.current
    if (!el) return
    el.scrollBy({ left: direction * Math.max(320, el.clientWidth * 0.72), behavior: 'smooth' })
  }

  return (
    <section className="home-section">
      <div className="home-section-header home-continue-header">
        <h2 className="home-section-title">继续观看</h2>
        <div className="home-scroll-actions" aria-label="继续观看滚动控制">
          <button
            type="button"
            className="home-scroll-button"
            aria-label="向左滚动继续观看"
            onClick={() => scroll(-1)}
          >
            <span className="home-scroll-icon" aria-hidden="true">
              ‹
            </span>
          </button>
          <button
            type="button"
            className="home-scroll-button"
            aria-label="向右滚动继续观看"
            onClick={() => scroll(1)}
          >
            <span className="home-scroll-icon" aria-hidden="true">
              ›
            </span>
          </button>
        </div>
      </div>
      <div ref={stripRef} className="home-continue-strip">
        {recentMovies.map((movie, index) => (
          <article
            key={movie.id}
            className="home-continue-item"
            style={
              { '--home-opening-index': Math.min(index, HOME_OPENING_MAX_ITEMS) } as CSSProperties
            }
          >
            <CardLink href={`/detail/${movie.id}`} aria-label={getHomeContinueTitle(movie)} onOpen={() => onOpen(movie.id)}>
              <div className="home-continue-cover">
                <div className="home-continue-cover-placeholder">暂无继续观看封面</div>
                <img
                  src={getHomeContinueCoverSrc(movie, api)}
                  alt={getHomeContinueTitle(movie)}
                  loading="lazy"
                  onError={e => {
                    ;(e.currentTarget as HTMLImageElement).style.display = 'none'
                  }}
                />
                <div className="home-continue-cover-shade" />
                <div className="home-continue-progress-track" aria-hidden="true">
                  <div
                    className="home-continue-progress-bar"
                    style={{
                      width: `${Math.max(0, Math.min(100, movie.progress_percent || 0))}%`,
                    }}
                  />
                </div>
              </div>
              <div className="home-continue-meta">
                <p className="home-continue-title">{getHomeContinueTitle(movie)}</p>
                <p className="home-continue-subtitle">{getHomeContinueSubtitle(movie)}</p>
              </div>
            </CardLink>
          </article>
        ))}
      </div>
    </section>
  )
}
