/**
 * Home feature package — the API surface, rebuilt on `ctx.api`.
 *
 * `03-contracts.md` §9 says a feature package talks to the backend through
 * `FeatureContext.api` and never imports the shell's endpoint barrel. This module
 * is that translation layer, and it is shaped as a **drop-in for `api`** on
 * purpose: every method keeps the name, the arguments and the response type the
 * page already used, so `Home.tsx` did not have to be rewritten at every call
 * site. That is what keeps behaviour identical against the frozen Python backend
 * (ADR-001) — the wire format is unchanged, only the transport is scoped.
 *
 * What changes for the better:
 * - **cancellation**: every request carries `ctx.lifetime.signal` automatically
 *   (`sdk/context/apiClient.ts`), so `dispose()` cancels in-flight reads instead
 *   of letting them land on an unmounted page;
 * - **cache scope**: `ctx.api`'s cache key includes server + token fingerprint +
 *   active library + feature id + contract version (`03 §9`), which is what fixes
 *   K-05 for this page — the old `api.folders()` cache key was just
 *   `folders_<library>`.
 */

import type { FeatureContext } from '../../sdk/context/types'
import type {
  Config,
  FolderNode,
  FolderSpecialsResponse,
  LibrarySetting,
  ManualScraperName,
  MediaRoot,
  Movie,
  ScrapeMediaType,
  ScrapeSearchResponse,
  ScrapeSearchResult,
  ScraperInfo,
} from '../../sdk/api/types'

function withLibrary(ctx: FeatureContext): string {
  return ctx.session.activeLibrary()
}

function query(params: Record<string, string | number | undefined>): string {
  const search = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value === undefined || value === '') continue
    search.set(key, String(value))
  }
  const text = search.toString()
  return text ? `?${text}` : ''
}

export interface SearchBackdrop {
  source_id: string
  source: string
  media_type?: string
  backdrop_url?: string
  poster_url?: string
}

export interface AlternativeCover {
  url: string
  source: string
}

export function createHomeApi(ctx: FeatureContext) {
  const get = ctx.api.get.bind(ctx.api)
  const post = ctx.api.post.bind(ctx.api)
  const put = ctx.api.put.bind(ctx.api)

  return {
    // ─── reads ───────────────────────────────────────────────────────────────
    folders: (signal?: AbortSignal) => {
      const lib = withLibrary(ctx)
      return get<{ tree: FolderNode[] }>(
        `/folders${lib ? `?media_root=${encodeURIComponent(lib)}` : ''}`,
        signal ? { signal } : undefined,
      )
    },

    mediaRoots: (signal?: AbortSignal) =>
      get<{ items: MediaRoot[] }>('/media-roots', signal ? { signal } : undefined),

    scrapers: (signal?: AbortSignal) =>
      get<{ items: ScraperInfo[] }>('/scrapers', signal ? { signal } : undefined),

    getConfig: (signal?: AbortSignal) => get<Config>('/config', signal ? { signal } : undefined),

    librarySettings: (signal?: AbortSignal) =>
      get<LibrarySetting[]>('/library-settings', signal ? { signal } : undefined),

    /** `limit` is positional, exactly like the old endpoint method. */
    getRecentWatched: (limit?: number, offset?: number, signal?: AbortSignal) =>
      get<{ movies: Movie[]; total: number }>(
        `/recent-watched${query({ limit, offset, media_root: withLibrary(ctx) })}`,
        signal ? { signal } : undefined,
      ),

    movies: (params: {
      folder?: string
      media_root?: string
      limit?: number
      offset?: number
      sort?: string
    }) =>
      get<{ movies: Movie[]; total: number }>(
        `/movies${query({
          folder: params.folder,
          media_root: params.media_root || withLibrary(ctx),
          limit: params.limit,
          offset: params.offset,
          sort: params.sort,
        })}`,
      ),

    /** 直接放在媒体库根目录的影片；Python 后端没有这个接口。 */
    looseMovies: (params: { sort: string; limit: number; offset: number }, signal: AbortSignal) =>
      get<{ movies: Movie[]; total: number }>(
        `/loose-movies${query({ media_root: withLibrary(ctx), ...params })}`,
        { signal },
      ),

    getAlternativeCovers: (movieId: number) =>
      get<{ covers: AlternativeCover[] }>(`/movies/${movieId}/alternative-covers`),

    // ─── writes ──────────────────────────────────────────────────────────────
    setFolderWatched: (folder: string, mediaRoot: string, watched: boolean) =>
      post<{ ok: boolean }>('/folder/watched', { folder, media_root: mediaRoot, watched }),

    setFolderSpecials: async (folder: string, mediaRoot: string | undefined, showSpecials: boolean) => {
      const result = await post<FolderSpecialsResponse>('/folder/specials', {
        folder,
        media_root: mediaRoot || withLibrary(ctx),
        show_specials: showSpecials,
      })
      ctx.api.clear()
      return result
    },

    rescrapeFolder: (folder: string, mediaRoot: string) =>
      post<{ ok: boolean; rescraped: number; total: number }>('/rescrape-folder', {
        folder,
        media_root: mediaRoot,
      }),

    searchScrape: (searchQuery: string, scraper?: string, mediaRoot?: string, signal?: AbortSignal) =>
      post<ScrapeSearchResponse>(
        '/search-scrape',
        {
          query: searchQuery,
          scraper: scraper || 'tmdb_movie',
          media_root: mediaRoot || withLibrary(ctx),
        },
        signal ? { signal } : undefined,
      ),

    fetchSearchBackdrops: (results: unknown[]) =>
      post<{ backdrops: SearchBackdrop[] }>('/search-backdrops', { results }),

    applyFolderScrape: (
      folder: string,
      mediaRoot: string,
      sourceId: string,
      source: string,
      mediaType: ScrapeMediaType,
    ) =>
      post<{ ok: boolean; source: string; title: string; affected?: number }>('/apply-folder-scrape', {
        folder,
        media_root: mediaRoot,
        source_id: sourceId,
        source,
        media_type: mediaType,
      }),

    changeFolderBackdrop: (folder: string, mediaRoot: string, url: string) =>
      post<{ ok: boolean }>('/folder/backdrop', { folder, media_root: mediaRoot, url }),

    changeFolderCover: (folder: string, mediaRoot: string, url: string) =>
      post<{ ok: boolean }>('/folder/cover', { folder, media_root: mediaRoot, url }),

    editFolder: (folder: string, mediaRoot: string, fields: Record<string, unknown>) =>
      put<{ ok: boolean }>('/folder/edit', { folder, media_root: mediaRoot, fields }),

    deleteFolder: (folder: string, mediaRoot: string) =>
      post<{ ok: boolean; deleted: number }>('/folder/delete', { folder, media_root: mediaRoot }),

    // ─── media URLs (ctx.media, so the media token is attached identically) ───
    coverUrl: (id: number) => ctx.media.resolve(`/api/cover/${id}`),
    continueCoverUrl: (id: number) => ctx.media.resolve(`/api/continue-cover/${id}`),
    episodeStillUrl: (id: number) => ctx.media.resolve(`/api/episode-still/${id}`),
    mediaUrl: (path: string) => ctx.media.resolve(path),

    /** `clearCache()` in the old code: the page's own reads must not serve stale data. */
    clearCache: () => ctx.api.clear(),
  }
}

export type HomeApi = ReturnType<typeof createHomeApi>

/** Same `normalizeScraperOptions` contract the page used, kept by name. */
export type { ManualScraperName, ScrapeSearchResult }
