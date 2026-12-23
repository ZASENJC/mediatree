/**
 * Browse feature package — the page (`04-hot-swap.md` §6, `03-contracts.md` §9).
 *
 * Migrated from `pages/browse/Browse.tsx`, then `features/browse/Browse.tsx`,
 * which imported the shell's `api`, `store`, `cache` and `scroll` singletons. Every
 * one of those now comes from the `FeatureContext`:
 *
 * - `api.movies()` / `api.folders()` → `runtime.api` on top of `ctx.api`,
 * - `getCached` / `setCache` → `ctx.api`'s scoped cache (same 120 s TTL, K-05 fix),
 * - `getExcluded` / `setExcluded` → `ctx.storage.raw` (`mediatree_excluded`, §5 —
 *   the key keeps its name and its JSON-array format),
 * - `saveScrollPos` → `runtime.saveScroll` on `ctx.storage.session` (`scroll_*`),
 * - `useNavigate` / `useSearchParams` → `ctx.navigate` + the mount props' `search`
 *   (CCR-001: a package may not own router state),
 * - `window.setTimeout` for the mobile drawer and the opening animation →
 *   `runtime.timers` (`ctx.lifetime`), so `dispose()` clears them (§6.3).
 *
 * `BROWSE_SORT_OPTIONS` still comes from `sdk/sortOptions.ts`: B11 §8 confirmed
 * that file is **live** (three importers) and must not be deleted.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react'
import type { FeatureContext, MountProps } from '../../sdk/context/types'
import type { FolderNode, Movie } from '../../sdk/api/types'
import { hasRootFolder, replaceRootFolder, ROOT_FOLDER } from '../../sdk/folders'
import { WatchedBadge } from '../../components/WatchedBadge'
import { CardLink } from '../../components/CardLink'
import { ModalPanel } from '../../components/ModalPanel'
import SortDropdown from '../../components/SortDropdown'
import { useRestoreScroll } from '../../sdk/scroll'
import { BROWSE_SORT_OPTIONS } from '../../sdk/sortOptions'
import { LoadFailure } from '../../components/LoadFailure'
import { isAbortError } from '../../sdk/api/errors'
import type { BrowseRuntime } from './runtime'

const MOBILE_TREE_EXIT_MS = 300
const BROWSE_OPENING_ANIMATION_MS = 1680
const BROWSE_OPENING_MAX_ITEMS = 48

export interface BrowsePageProps {
  ctx: FeatureContext
  runtime: BrowseRuntime
  mountProps: MountProps
}

export default function BrowsePage({ ctx, runtime, mountProps }: BrowsePageProps) {
  const params = useMemo(() => new URLSearchParams(mountProps.search || ''), [mountProps.search])
  const initFolder = params.get('folder') || ''
  const initActress = params.get('actress') || ''
  const initStaff = params.get('staff') || ''
  const initCode = params.get('code') || ''
  const initMediaRoot = params.get('media_root') || ''
  const sort = params.get('sort') || 'created_desc'

  const [movies, setMovies] = useState<Movie[]>([])
  const [total, setTotal] = useState(0)
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<unknown>(null)
  const [attempt, setAttempt] = useState(0)
  const [page, setPage] = useState(0)
  const [folder, setFolder] = useState(initFolder)
  const [actress, setActress] = useState(initActress)
  const [staff, setStaff] = useState(initStaff)
  const [codeQuery, setCodeQuery] = useState(initCode)
  const [folders, setFolders] = useState<FolderNode[]>([])
  const [excluded, setExcludedState] = useState<Set<string>>(() => runtime.excluded())
  const [mobileTreeOpen, setMobileTreeOpen] = useState(false)
  const [mobileTreeClosing, setMobileTreeClosing] = useState(false)
  const [browseOpening, setBrowseOpening] = useState(false)
  const mobileTreeCloseTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const browseOpeningStartedRef = useRef(false)
  const pageSize = 48

  /** `snapshot()` reads these; they mirror the values the user has chosen. */
  useEffect(() => {
    runtime.publishSnapshotInputs({ sort, searchQuery: codeQuery, folder, page })
  }, [runtime, sort, codeQuery, folder, page])

  // 页面开着时网址里的筛选变了，例如从某位演员的影片点回“浏览”。
  useEffect(() => {
    setFolder(initFolder)
    setActress(initActress)
    setStaff(initStaff)
    setCodeQuery(initCode)
  }, [initFolder, initActress, initStaff, initCode])

  // Restored snapshots: open on the page the previous version was showing.
  useEffect(() => {
    const restored = runtime.restored
    if (!restored) return
    if (restored.page > 0) setPage(restored.page)
    if (restored.folder) setFolder(restored.folder)
    if (restored.searchQuery) setCodeQuery(restored.searchQuery)
  }, [runtime])

  const sortedFolders = useMemo(() => {
    const toTime = (value?: string) => (value ? new Date(value).getTime() || 0 : 0)
    const sortNodes = (nodes: FolderNode[]): FolderNode[] => {
      let sorted = [...nodes]
      if (sort === 'random') {
        sorted = sorted.sort(() => Math.random() - 0.5)
      } else if (sort === 'name') {
        sorted = sorted.sort((a, b) => a.name.localeCompare(b.name, 'zh-CN'))
      } else if (sort === 'created_asc') {
        sorted = sorted.sort((a, b) => toTime(a.created_max) - toTime(b.created_max))
      } else if (sort === 'release_date_asc') {
        sorted = sorted.sort((a, b) => toTime(a.release_date_max) - toTime(b.release_date_max))
      } else if (sort === 'release_date_desc') {
        sorted = sorted.sort((a, b) => toTime(b.release_date_max) - toTime(a.release_date_max))
      } else {
        sorted = sorted.sort((a, b) => toTime(b.created_max) - toTime(a.created_max))
      }
      return sorted.map(node => ({
        ...node,
        children: node.children ? sortNodes(node.children) : undefined,
      }))
    }
    return sortNodes(folders)
  }, [folders, sort])

  useEffect(() => {
    runtime.api
      .folders()
      .then(async ({ tree }) => {
        // 以前取消勾选过的要留着，否则没有地方再勾回来。
        const keep = hasRootFolder(tree)
          && (runtime.excluded().has(ROOT_FOLDER) || !await runtime.api.listsLooseMovies())
        setFolders(replaceRootFolder(tree, keep))
      })
      .catch(() => {})
  }, [runtime])

  useEffect(() => {
    setPage(0)
  }, [folder, actress, staff, sort, codeQuery])

  useEffect(() => {
    setLoading(true)
    // One abortable, generation-guarded read per (filters, page): a slow page-0
    // response can no longer overwrite a fresh page-1 one.
    runtime
      .loadMovies({
        folder: folder || undefined,
        actress: actress || undefined,
        staff: staff || undefined,
        code: codeQuery || undefined,
        media_root: initMediaRoot || undefined,
        sort,
        limit: pageSize,
        offset: page * pageSize,
      })
      .then(data => {
        setMovies(data.movies)
        setTotal(data.total)
        setLoadError(null)
        setLoading(false)
      })
      .catch(error => {
        // An abort means a newer request owns the state; nothing to report.
        if (isAbortError(error) || runtime.disposed) return
        setLoadError(error)
        setLoading(false)
      })
  }, [runtime, folder, actress, staff, page, sort, codeQuery, initMediaRoot, attempt])

  useRestoreScroll(!loading, runtime.restoreScroll)

  const toggleExclude = useCallback(
    (path: string) => {
      setExcludedState(prev => {
        const n = new Set(prev)
        if (n.has(path)) n.delete(path)
        else n.add(path)
        runtime.setExcluded(n)
        return n
      })
    },
    [runtime],
  )

  const totalPages = Math.ceil(total / pageSize)

  const getDisplayTitle = (movie: Movie) => {
    try {
      const parts = movie.path.split('/')
      const filename = parts[parts.length - 1]
      const stem = filename.replace(/\.[^/.]+$/, '')
      return stem || movie.code
    } catch {
      return movie.code
    }
  }

  const handleSortChange = (key: string) => {
    const p = new URLSearchParams(mountProps.search || '')
    if (key === 'created_desc') p.delete('sort')
    else p.set('sort', key)
    if (folder) p.set('folder', folder)
    if (actress) p.set('actress', actress)
    if (staff) p.set('staff', staff)
    if (codeQuery) p.set('code', codeQuery)
    ctx.navigate(`/browse?${p.toString()}`, { replace: true })
  }

  const openMobileTree = useCallback(() => {
    if (mobileTreeCloseTimer.current) {
      runtime.timers.clearTimeout(mobileTreeCloseTimer.current)
      mobileTreeCloseTimer.current = null
    }
    setMobileTreeClosing(false)
    setMobileTreeOpen(true)
  }, [runtime])

  const closeMobileTree = useCallback(() => {
    if (!mobileTreeOpen || mobileTreeClosing) return
    setMobileTreeClosing(true)
    mobileTreeCloseTimer.current = runtime.timers.setTimeout(() => {
      setMobileTreeOpen(false)
      setMobileTreeClosing(false)
      mobileTreeCloseTimer.current = null
    }, MOBILE_TREE_EXIT_MS)
  }, [runtime, mobileTreeClosing, mobileTreeOpen])

  useEffect(
    () => () => {
      if (mobileTreeCloseTimer.current) {
        runtime.timers.clearTimeout(mobileTreeCloseTimer.current)
        mobileTreeCloseTimer.current = null
      }
    },
    [runtime],
  )

  useEffect(() => {
    if (loading || browseOpeningStartedRef.current) return
    browseOpeningStartedRef.current = true
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return

    setBrowseOpening(true)
    const timer = runtime.timers.setTimeout(() => setBrowseOpening(false), BROWSE_OPENING_ANIMATION_MS)
    return () => runtime.timers.clearTimeout(timer)
  }, [runtime, loading])

  const handleFolderSelect = (path: string) => {
    setFolder(path)
    closeMobileTree()
    const p = new URLSearchParams()
    if (path) p.set('folder', path)
    if (sort !== 'created_desc') p.set('sort', sort)
    ctx.navigate(`/browse?${p.toString()}`, { replace: true })
  }

  const renderFolderTree = (scrollClass = 'max-h-[65vh]') => (
    <div className={`space-y-0.5 overflow-y-auto pr-1 ${scrollClass}`}>
      {sortedFolders.length === 0 ? (
        <p className="text-xs text-gray-600 px-2">无文件夹</p>
      ) : (
        <TreeChildren
          nodes={sortedFolders}
          render={node => (
            <TreeItem
              key={node.path}
              node={node}
              selectedPath={folder}
              onSelect={handleFolderSelect}
              excluded={excluded}
              onToggleExclude={toggleExclude}
              depth={0}
            />
          )}
        />
      )}
    </div>
  )

  return (
    <div
      className={`home-aligned-page browse-page space-y-5 ${browseOpening ? 'is-browse-opening' : ''}`}
    >
      <div className="home-section-header browse-library-header">
        <div className="min-w-0">
          <div className="flex min-w-0 items-center gap-2">
            <button
              onClick={openMobileTree}
              className="glass-button h-9 w-9 shrink-0 p-0 lg:hidden"
              aria-label="打开文件夹"
            >
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" className="h-5 w-5">
                <path strokeLinecap="round" d="M4 7h16M4 12h16M4 17h16" />
              </svg>
            </button>
            <div className="min-w-0">
              <h2 className="home-section-title truncate">
                {staff
                  ? `Staff: ${decodeURIComponent(staff)}`
                  : actress
                    ? `演员: ${decodeURIComponent(actress)}`
                    : codeQuery
                      ? `搜索: ${decodeURIComponent(codeQuery)}`
                      : folder
                        ? `浏览: ${decodeURIComponent(folder)}`
                        : '全部影片'}
              </h2>
              <p className="mt-1 text-xs text-gray-500">共 {total} 部</p>
            </div>
          </div>
        </div>
        <SortDropdown
          options={BROWSE_SORT_OPTIONS}
          current={sort}
          onChange={handleSortChange}
          variant="menu"
          size="heading"
        />
      </div>

      {mobileTreeOpen && (
        <div className="fixed inset-0 z-50 lg:hidden">
          <div
            className={`absolute inset-0 bg-black/20 ${mobileTreeClosing ? 'mobile-folder-backdrop-out' : 'mobile-folder-backdrop-in'}`}
            onClick={closeMobileTree}
          />
          <ModalPanel
            aria-label="文件夹"
            onClose={closeMobileTree}
            className={`mobile-folder-drawer absolute left-0 top-0 flex h-full w-[82vw] max-w-xs flex-col overflow-hidden rounded-r-[2rem] bg-[rgba(8,10,18,0.86)] p-4 shadow-[24px_0_80px_rgba(0,0,0,0.42),inset_-1px_0_0_rgba(255,255,255,0.08)] backdrop-blur-2xl ${mobileTreeClosing ? 'mobile-folder-drawer-out' : 'mobile-folder-drawer-in'}`}
          >
            <div className="mb-3 flex items-center justify-between">
              <div>
                <p className="text-xs uppercase tracking-[0.2em] text-apple-blue/70">Folders</p>
                <h2 className="text-sm font-semibold text-white">文件夹</h2>
              </div>
              <button
                onClick={closeMobileTree}
                className="glass-button h-8 w-8 p-0 text-gray-300"
                aria-label="关闭文件夹"
              >
                ×
              </button>
            </div>
            {renderFolderTree('min-h-0 flex-1')}
          </ModalPanel>
        </div>
      )}

      <div className="flex gap-10">
        <div className="hidden w-60 shrink-0 lg:block">
          <div className="glass-panel sticky top-28 p-4">
            <h3 className="mb-3 text-xs font-medium uppercase tracking-[0.24em] text-gray-500">
              文件夹
            </h3>
            {renderFolderTree()}
          </div>
        </div>

        <div className="min-w-0 flex-1">
          {loading ? (
            <div className="home-poster-grid media-grid" data-media-grid-motion="feature">
              {Array.from({ length: 12 }).map((_, i) => (
                <div
                  key={i}
                  className="home-poster-card aspect-[2/3] animate-pulse rounded-2xl bg-white/[0.06] media-grid-card"
                />
              ))}
            </div>
          ) : loadError ? (
            <LoadFailure error={loadError} onRetry={() => setAttempt(value => value + 1)} />
          ) : movies.length === 0 ? (
            <div className="glass-panel py-20 text-center text-gray-500">
              <p className="mb-2 text-3xl font-light text-white/60">--</p>
              <p>没有找到影片</p>
            </div>
          ) : (
            <>
              <div className="home-poster-grid media-grid" data-media-grid-motion="feature">
                {movies.map((movie, index) => (
                  <div
                    key={movie.id}
                    className="glass-card apple-focus home-poster-card media-grid-card group cursor-pointer overflow-hidden"
                    style={
                      {
                        '--home-opening-index': Math.min(index, BROWSE_OPENING_MAX_ITEMS),
                      } as CSSProperties
                    }
                  >
                    <CardLink
                      href={`/detail/${movie.id}`}
                      aria-label={getDisplayTitle(movie)}
                      onOpen={() => {
                        runtime.saveScroll()
                        ctx.navigate(`/detail/${movie.id}`)
                      }}
                      className="relative aspect-[2/3] overflow-hidden bg-white/[0.04]"
                    >
                      <img
                        src={runtime.api.coverUrl(movie.id)}
                        alt={movie.code}
                        className="h-full w-full object-cover transition-transform duration-500 group-hover:scale-105"
                        loading="lazy"
                        onError={e => {
                          ;(e.target as HTMLImageElement).style.display = 'none'
                        }}
                      />
                      {(() => {
                        const watched = !!(movie.tags || []).includes('watched')
                        const progress = Math.max(0, Math.min(100, movie.progress_percent || 0))
                        return (
                          <>
                            <WatchedBadge watched={watched} />
                            {!watched && progress > 0 && progress < 90 && (
                              <div className="absolute bottom-0 left-0 right-0 z-20 h-1 bg-white/15 backdrop-blur">
                                <div
                                  className="h-full rounded-r-full bg-apple-blue shadow-glow"
                                  style={{ width: `${progress}%` }}
                                />
                              </div>
                            )}
                          </>
                        )
                      })()}
                      <div className="absolute inset-0 bg-gradient-to-t from-black via-black/35 to-transparent opacity-95" />
                      <div className="absolute bottom-0 left-0 right-0 min-w-0 p-3">
                        <p className="line-clamp-2 break-words text-sm font-semibold leading-snug text-white drop-shadow">
                          {getDisplayTitle(movie)}
                        </p>
                        <div className="mt-1 flex items-center gap-2 text-xs text-gray-400">
                          <span className="truncate">{movie.code}</span>
                          {movie.duration && <span className="shrink-0">{movie.duration}分</span>}
                        </div>
                      </div>
                    </CardLink>
                  </div>
                ))}
              </div>

              {totalPages > 1 && (
                <div className="mt-8 flex items-center justify-center gap-2">
                  <button
                    onClick={() => setPage(Math.max(0, page - 1))}
                    disabled={page === 0}
                    className="glass-button px-4 py-2 text-sm"
                  >
                    上一页
                  </button>
                  <span className="glass-chip px-3 py-2 text-sm text-gray-300">
                    {page + 1} / {totalPages}
                  </span>
                  <button
                    onClick={() => setPage(Math.min(totalPages - 1, page + 1))}
                    disabled={page >= totalPages - 1}
                    className="glass-button px-4 py-2 text-sm"
                  >
                    下一页
                  </button>
                </div>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  )
}

function TreeItem({
  node,
  selectedPath,
  onSelect,
  excluded,
  onToggleExclude,
  depth,
}: {
  node: FolderNode
  selectedPath: string
  onSelect: (path: string) => void
  excluded: Set<string>
  onToggleExclude: (path: string) => void
  depth: number
}) {
  const [open, setOpen] = useState(depth < 2)
  const hasChildren = node.children && node.children.length > 0
  const isSelected = selectedPath === node.path
  const included = !excluded.has(node.path)

  return (
    <div>
      <div
        className={`group flex items-center gap-1 rounded-xl px-2 py-1 text-sm transition-all ${
          isSelected
            ? 'border border-apple-blue/30 bg-apple-blue/15 text-apple-blue shadow-glow'
            : 'text-gray-400 hover:bg-white/[0.08] hover:text-white'
        }`}
        style={{ paddingLeft: `${depth * 16 + 8}px` }}
      >
        {hasChildren && (
          <span
            onClick={e => {
              e.stopPropagation()
              setOpen(!open)
            }}
            className="w-4 shrink-0 cursor-pointer text-center text-[10px] text-gray-500 hover:text-white"
          >
            {open ? '▼' : '▶'}
          </span>
        )}
        {!hasChildren && <span className="w-4 shrink-0" />}
        <input
          type="checkbox"
          checked={included}
          onChange={e => {
            e.stopPropagation()
            onToggleExclude(node.path)
          }}
          aria-label={`显示“${node.name}”里的影片`}
          className="h-3 w-3 shrink-0 cursor-pointer rounded accent-apple-blue"
        />
        <span
          onClick={() => onSelect(node.path)}
          className={`min-w-0 flex-1 cursor-pointer truncate ${included ? '' : 'opacity-40'}`}
        >
          {node.name}
        </span>
        {node.movie_count > 0 && (
          <span className="shrink-0 rounded-full bg-white/[0.08] px-1.5 py-0.5 text-[10px] text-gray-500">
            {node.movie_count}
          </span>
        )}
      </div>
      {open && hasChildren && (
        <TreeChildren
          nodes={node.children!}
          render={child => (
            <TreeItem
              key={child.path + (child.name || '')}
              node={child}
              selectedPath={selectedPath}
              onSelect={onSelect}
              excluded={excluded}
              onToggleExclude={onToggleExclude}
              depth={depth + 1}
            />
          )}
        />
      )}
    </div>
  )
}

const TREE_BATCH = 200
const TREE_ROW_HEIGHT = 32

/** 上千个子目录一次画出来会卡住页面：先画一批，其余占好高度，滚到时再补。 */
function TreeChildren({ nodes, render }: { nodes: FolderNode[]; render: (node: FolderNode) => ReactNode }) {
  const [shown, setShown] = useState(TREE_BATCH)
  const restRef = useRef<HTMLDivElement>(null)
  const rest = nodes.length - shown
  useEffect(() => {
    const element = restRef.current
    if (!element) return
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) setShown(count => count + TREE_BATCH)
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [shown, nodes])

  return (
    <>
      {nodes.slice(0, shown).map(render)}
      {rest > 0 && <div ref={restRef} style={{ height: rest * TREE_ROW_HEIGHT }} />}
    </>
  )
}
