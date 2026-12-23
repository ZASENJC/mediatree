import { useState, type CSSProperties, type MouseEvent } from 'react'
import { errorText } from '../../sdk/api/errors'
import type { FolderNode } from '../../sdk/api/types'
import {
  folderParams,
  getFolderCoverSrc,
  getFolderLocalKey,
  getHomeFolderTitle,
  getHomeFolderWatchState,
  getHomeFolderYear,
  HOME_OPENING_MAX_ITEMS,
} from './homeCards'
import type { HomeRuntime } from './runtime'

function CheckIcon({ className = 'h-4 w-4' }: { className?: string }) {
  return (
    <svg
      className={className}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <polyline points="20 6 9 17 4 12" />
    </svg>
  )
}

/** 点了“已看”先改卡片，服务器拒绝时恢复原样。 */
export function useFolderWatched({ ctx, api }: HomeRuntime) {
  const [overrides, setOverrides] = useState<Record<string, boolean>>({})

  const toggle = async (e: MouseEvent, node: FolderNode) => {
    e.stopPropagation()
    const key = getFolderLocalKey(node)
    const current = overrides[key] ?? !!node.folder_watched
    const newVal = !current
    setOverrides(prev => ({ ...prev, [key]: newVal }))
    try {
      await api.setFolderWatched(node.path, node.media_root || '', newVal)
    } catch (error) {
      setOverrides(prev => ({ ...prev, [key]: current }))
      ctx.ui.toast(errorText(error, '标记失败'))
    }
  }

  return { overrides, toggle }
}

export function FolderGrid({ tree, runtime, watched, coverVersion, hideTitle, showSourceName, onOpen, onMenu }: {
  tree: FolderNode[]
  runtime: HomeRuntime
  watched: ReturnType<typeof useFolderWatched>
  coverVersion: number
  hideTitle?: boolean
  showSourceName?: boolean
  onOpen: (e: MouseEvent<HTMLAnchorElement>, node: FolderNode, coverSrc: string | null) => void
  onMenu: (e: MouseEvent, node: FolderNode) => void
}) {
  const { api } = runtime
  return (
    <div className="home-poster-grid media-grid" data-media-grid-motion="feature">
      {tree.map((node, index) => {
        const coverSrc = getFolderCoverSrc(node, api, coverVersion)
        const localKey = getFolderLocalKey(node)
        const watchState = getHomeFolderWatchState(node, watched.overrides[localKey])
        const statusText = watchState.watched ? '已看完' : `未观看 ${watchState.unwatchedCount} 集`
        const yearText = getHomeFolderYear(node)
        const titleText = getHomeFolderTitle(node, showSourceName)
        return (
          <div
            key={localKey}
            onContextMenu={e => onMenu(e, node)}
            className="home-poster-card media-grid-card group cursor-pointer"
            style={
              { '--home-opening-index': Math.min(index, HOME_OPENING_MAX_ITEMS) } as CSSProperties
            }
          >
            <a
              href={`/folder?${folderParams(node)}`}
              className="home-poster-link"
              aria-label={`${titleText}，${statusText}`}
              onClick={e => {
                // 在新标签页打开交给浏览器。
                if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return
                e.preventDefault()
                onOpen(e, node, coverSrc)
              }}
            >
              <div className="home-poster-cover relative aspect-[2/3] bg-white/[0.04]">
                {coverSrc ? (
                  <img
                    // 换了地址就用新元素：加载失败的会被隐藏。
                    key={coverSrc}
                    src={coverSrc}
                    className="h-full w-full object-cover transition-transform duration-500 group-hover:scale-105"
                    alt={node.name}
                    loading="lazy"
                    onError={e => {
                      ;(e.target as HTMLImageElement).style.display = 'none'
                    }}
                  />
                ) : (
                  <div className="flex h-full w-full items-center justify-center text-4xl text-white/10" />
                )}
                <span
                  className={`home-poster-watch-status absolute right-2 top-2 z-20 flex h-7 min-w-7 items-center justify-center rounded-full px-2 text-xs font-bold shadow-lg backdrop-blur-xl ${
                    watchState.watched
                      ? 'border border-apple-mint/40 bg-apple-mint/85 text-white'
                      : 'border border-apple-blue/35 bg-apple-blue/85 text-white'
                  }`}
                  title={statusText}
                >
                  {watchState.watched ? <CheckIcon className="h-3.5 w-3.5" /> : (watchState.unwatchedCount > 99 ? '99+' : watchState.unwatchedCount)}
                </span>
              </div>
              {!hideTitle && (
                <div className="home-poster-meta min-w-0 text-center">
                  <p className="home-poster-title line-clamp-2 break-words text-sm font-medium leading-snug text-white/90">
                    {titleText}
                  </p>
                  <p className="home-poster-year mt-1 truncate text-xs text-gray-500">
                    {yearText || '年份未知'}
                  </p>
                </div>
              )}
            </a>
            <div className="pointer-events-none absolute inset-x-0 top-0 aspect-[2/3]">
              <button
                onClick={e => watched.toggle(e, node)}
                className={`home-poster-watched-action absolute bottom-2 right-2 z-30 flex h-8 w-8 items-center justify-center rounded-full shadow-lg backdrop-blur-xl transition-all ${
                  watchState.watched
                    ? 'border border-apple-mint/50 bg-apple-mint/85 text-white'
                    : 'border border-white/20 bg-black/55 text-white/80 hover:border-apple-mint/45 hover:bg-apple-mint/85 hover:text-white'
                }`}
                title={watchState.watched ? '取消已看' : '标记已看'}
                aria-label={watchState.watched ? '取消已看' : '标记已看'}
              >
                <CheckIcon className="h-4 w-4" />
              </button>
            </div>
          </div>
        )
      })}
    </div>
  )
}
