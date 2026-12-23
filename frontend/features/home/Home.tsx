/**
 * 首页。所有请求、定时器、跳转和提示都经过 `mount()` 拿到的 `ctx` 与 `runtime`，
 * 卸载时才能一起取消（`04-hot-swap.md` §6.3）；不要直接用 `sdk/api` 或路由。
 */
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
} from 'react'
import { createPortal } from 'react-dom'
import { LoadFailure } from '../../components/LoadFailure'
import SortDropdown from '../../components/SortDropdown'
import { isAbortError } from '../../sdk/api/errors'
import type { FolderNode, Movie, ScraperInfo } from '../../sdk/api/types'
import type { FeatureContext, MountProps } from '../../sdk/context/types'
import { replaceRootFolder } from '../../sdk/folders'
import { normalizeScraperOptions } from '../../sdk/scrapers'
import { useRestoreScroll } from '../../sdk/scroll'
import { ContinueStrip } from './ContinueStrip'
import { FolderGrid, useFolderWatched } from './FolderGrid'
import { getHomeFolderCount, normalizeSortParam, sortMovies, sortOptions } from './homeCards'
import { LooseMoviesSection, NoFolders } from './LooseMoviesSection'
import type { HomeRuntime } from './runtime'
import { useCachedCovers } from './useCachedCovers'
import { useFolderActions } from './useFolderActions'
import { useLooseMovies } from './useLooseMovies'

const HOME_RETURN_TRANSITION_MS = 520
const HOME_OPENING_ANIMATION_MS = 1680

type FolderTransitionState = {
  rect: {
    left: number
    top: number
    width: number
    height: number
  }
  coverSrc: string
  title: string
}

export interface HomePageProps {
  ctx: FeatureContext
  runtime: HomeRuntime
  mountProps: MountProps
}

export default function HomePage({ ctx, runtime, mountProps }: HomePageProps) {
  const { api } = runtime
  const sort = normalizeSortParam(mountProps.search)
  const initialHomeReturnTransitionRef = useRef<FolderTransitionState | null>(
    (ctx.locationState<{ homeReturnTransition?: FolderTransitionState }>() ?? null)?.homeReturnTransition ||
      null,
  )
  const initialHomeReturnTransition = initialHomeReturnTransitionRef.current
  const homeReturnStartedRef = useRef(false)
  const homeOpeningStartedRef = useRef(false)
  const routeSearch = mountProps.search || ''

  const [allFolders, setTree] = useState<FolderNode[]>([])
  useCachedCovers(runtime, allFolders, setTree)
  const loose = useLooseMovies(runtime, api, sort)
  const tree = useMemo(() => replaceRootFolder(allFolders, loose.unsupported), [allFolders, loose.unsupported])
  const [libraryScrapers, setLibraryScrapers] = useState<Record<string, string>>({})
  const [scraperOptions, setScraperOptions] = useState<ScraperInfo[]>(
    normalizeScraperOptions(undefined, false),
  )
  const [recentMovies, setRecentMovies] = useState<Movie[]>([])
  const [libraryLoading, setLibraryLoading] = useState(true)
  const [loadError, setLoadError] = useState<unknown>(null)
  const [recentLoading, setRecentLoading] = useState(true)
  const uiPrefs = runtime.uiPrefs()
  const [homeReturnTransition, setHomeReturnTransition] = useState<FolderTransitionState | null>(null)
  const [homeReturning, setHomeReturning] = useState(false)
  const [homeOpening, setHomeOpening] = useState(false)

  const showFolders = useCallback((nodes: FolderNode[]) => {
    const excluded = runtime.excluded()
    setTree(runtime.sortFolders(nodes.filter(node => getHomeFolderCount(node) > 0 && !excluded.has(node.path)), sort))
  }, [runtime, sort])

  const load = useCallback(() => {
    setLibraryLoading(true)
    // 三个请求同时发出，只有文件夹列表决定是否显示“加载中”。
    const settled = runtime
      .track('folders', signal =>
        api.folders(signal).then(data => {
          showFolders(data.tree)
          setLoadError(null)
          setLibraryLoading(false)
        }),
      )
      .catch(error => {
        if (isAbortError(error) || runtime.disposed) return
        setLoadError(error)
        setLibraryLoading(false)
      })
    runtime
      .track('media-roots', signal =>
        api.mediaRoots(signal).then(data => {
          const scrapers: Record<string, string> = {}
          ;(data.items || []).forEach(item => {
            scrapers[item.path] = item.scraper || 'auto'
          })
          setLibraryScrapers(scrapers)
        }),
      )
      .catch(() => {})
    runtime
      .track('scrapers', signal =>
        api.scrapers(signal).then(data => setScraperOptions(normalizeScraperOptions(data.items, false))),
      )
      .catch(() => {
        if (!runtime.disposed) setScraperOptions(normalizeScraperOptions(undefined, false))
      })
    return settled
  }, [runtime, api, showFolders])

  const loadRecent = useCallback(() => {
    setRecentLoading(true)
    return runtime
      .track('recent', signal =>
        api.getRecentWatched(200, undefined, signal).then(data => {
          setRecentMovies(sortMovies(data.movies, sort))
          setRecentLoading(false)
        }),
      )
      .catch(error => {
        if (!isAbortError(error) && !runtime.disposed) setRecentLoading(false)
      })
  }, [runtime, api, sort])

  useEffect(() => {
    load()
    loadRecent()
  }, [load, loadRecent])

  const watched = useFolderWatched(runtime)
  const actions = useFolderActions({
    runtime,
    load,
    refresh: async () => showFolders((await api.folders()).tree),
    scrapers: scraperOptions,
    libraryScrapers,
  })

  /** `snapshot()` 在旧实例卸载前同步读取，所以随时记下最新值。 */
  useEffect(() => {
    runtime.publishSnapshotInputs({
      sort,
      searchQuery: actions.scrapeQuery,
      activeFolderPath: actions.folder.path,
      activeMediaRoot: actions.folder.mediaRoot,
    })
  }, [runtime, sort, actions.scrapeQuery, actions.folder])

  useRestoreScroll(!libraryLoading && !recentLoading && !loose.loading, runtime.restoreScroll)

  useLayoutEffect(() => {
    if (!initialHomeReturnTransition) return
    if (libraryLoading || recentLoading || homeReturnStartedRef.current) return
    homeReturnStartedRef.current = true
    setHomeReturnTransition(initialHomeReturnTransition)
    setHomeReturning(true)
    ctx.navigate(`${window.location.pathname}${routeSearch}`, { replace: true })
    const clearReturningTimer = runtime.timers.setTimeout(() => setHomeReturning(false), HOME_RETURN_TRANSITION_MS)
    const clearTransitionTimer = runtime.timers.setTimeout(() => setHomeReturnTransition(null), HOME_RETURN_TRANSITION_MS)
    return () => {
      runtime.timers.clearTimeout(clearReturningTimer)
      runtime.timers.clearTimeout(clearTransitionTimer)
    }
  }, [ctx, runtime, initialHomeReturnTransition, libraryLoading, recentLoading, routeSearch])

  useEffect(() => {
    if (initialHomeReturnTransition || libraryLoading || recentLoading || homeOpeningStartedRef.current)
      return
    homeOpeningStartedRef.current = true
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return

    setHomeOpening(true)
    const timer = runtime.timers.setTimeout(() => setHomeOpening(false), HOME_OPENING_ANIMATION_MS)
    return () => runtime.timers.clearTimeout(timer)
  }, [runtime, initialHomeReturnTransition, libraryLoading, recentLoading])

  const handleSort = (s: string) => {
    ctx.navigate(`/?sort=${encodeURIComponent(s)}`, { replace: true })
  }

  const goFolder = (
    e: React.MouseEvent<HTMLDivElement>,
    node: FolderNode,
    coverSrc: string | null,
  ) => {
    const p = new URLSearchParams()
    p.set('path', node.path)
    if (node.media_root) p.set('media_root', node.media_root)
    runtime.saveScroll()
    loose.rememberShown()

    const prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    if (prefersReducedMotion || !coverSrc) {
      ctx.navigate(`/folder?${p.toString()}`)
      return
    }

    const sourceCover = e.currentTarget.querySelector('.home-poster-cover') as HTMLElement | null
    const rect = sourceCover?.getBoundingClientRect()
    if (!rect || rect.width <= 0 || rect.height <= 0) {
      ctx.navigate(`/folder?${p.toString()}`)
      return
    }

    const folderTransition: FolderTransitionState = {
      rect: {
        left: rect.left,
        top: rect.top,
        width: rect.width,
        height: rect.height,
      },
      coverSrc,
      title: node.name,
    }
    ctx.navigate(`/folder?${p.toString()}`, { state: { folderTransition } })
  }

  const goMovie = (movieId: number) => {
    runtime.saveScroll()
    loose.rememberShown()
    ctx.navigate(`/detail/${movieId}`)
  }

  if (libraryLoading || recentLoading) {
    return (
      <div className="flex items-center justify-center min-h-[60vh]">
        <div className="animate-pulse text-gray-400 text-lg">加载中...</div>
      </div>
    )
  }

  return (
    <div
      className={`home-page ${homeReturning ? 'is-home-returning' : ''} ${homeOpening ? 'is-home-opening' : ''}`}
    >
      {recentMovies.length > 0 && (
        <>
          <ContinueStrip recentMovies={recentMovies} api={api} onOpen={goMovie} />
          <div className="home-section-separator" aria-hidden="true" />
        </>
      )}

      <section className="home-section home-library-section">
        <div className="home-section-header home-library-header">
          <SortDropdown options={sortOptions} current={sort} onChange={handleSort} variant="menu" size="heading" />
        </div>

        {tree.length === 0 && loadError ? (
          <LoadFailure error={loadError} onRetry={() => { void load(); void loadRecent() }} />
        ) : tree.length === 0 ? (
          <NoFolders loose={loose} />
        ) : (
          <FolderGrid
            tree={tree}
            runtime={runtime}
            watched={watched}
            coverVersion={actions.coverVersion}
            hideTitle={uiPrefs.hideHomeTitleText}
            showSourceName={uiPrefs.showSourceName}
            onOpen={goFolder}
            onMenu={actions.openMenu}
          />
        )}
      </section>

      {!(tree.length === 0 && loadError) && (
        <LooseMoviesSection
          loose={loose}
          heading={tree.length > 0}
          hideTitle={uiPrefs.hideHomeTitleText}
          onOpen={movie => goMovie(movie.id)}
        />
      )}

      {actions.overlays}

      {homeReturnTransition && createPortal(
          <div
            className="home-folder-transition"
            aria-hidden="true"
            style={
              {
                '--home-folder-transition-left': `${homeReturnTransition.rect.left}px`,
                '--home-folder-transition-top': `${homeReturnTransition.rect.top}px`,
                '--home-folder-transition-width': `${homeReturnTransition.rect.width}px`,
                '--home-folder-transition-height': `${homeReturnTransition.rect.height}px`,
              } as CSSProperties
            }
          >
            <img
              src={homeReturnTransition.coverSrc}
              alt={homeReturnTransition.title}
              className="home-folder-transition-image"
            />
          </div>,
          document.body,
        )}
    </div>
  )
}
