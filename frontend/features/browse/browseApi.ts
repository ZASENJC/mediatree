/**
 * Browse feature package — the API surface, rebuilt on `ctx.api`.
 *
 * Same idea as `features/home/homeApi.ts`: the method names and payloads are the
 * ones the page already used, so the wire format on the frozen Python backend is
 * untouched (ADR-001), while the transport gains the two things the shell's
 * endpoint barrel could not give a package —
 *
 * - `ctx.lifetime.signal` on every request, so `dispose()` cancels reads;
 * - the scoped cache from `03-contracts.md` §9, which replaces the page's own
 *   `getCached('movies_' + JSON.stringify(params))` map. Same 120 s TTL, but the
 *   key now includes server + token fingerprint + active library + feature id +
 *   contract version, so switching library cannot serve another library's rows
 *   (K-05).
 */

import type { FeatureContext } from '../../sdk/context/types'
import { isUnsupported } from '../../sdk/api/errors'
import type { FolderNode, Movie } from '../../sdk/api/types'

export interface BrowseMovieParams {
  folder?: string
  actress?: string
  staff?: string
  code?: string
  media_root?: string
  sort: string
  limit: number
  offset: number
}

function toQuery(params: BrowseMovieParams, activeLibrary: string): string {
  const search = new URLSearchParams()
  search.set('sort', params.sort)
  search.set('limit', String(params.limit))
  search.set('offset', String(params.offset))
  if (params.folder) search.set('folder', params.folder)
  if (params.actress) search.set('actress', params.actress)
  if (params.staff) search.set('staff', params.staff)
  if (params.code) search.set('code', params.code)
  const library = params.media_root || activeLibrary
  if (library) search.set('media_root', library)
  return search.toString()
}

export function createBrowseApi(ctx: FeatureContext) {
  return {
    folders: () => {
      const library = ctx.session.activeLibrary()
      return ctx.api.get<{ tree: FolderNode[] }>(
        `/folders${library ? `?media_root=${encodeURIComponent(library)}` : ''}`,
      )
    },

    /** 首页能不能单独列出根目录的影片；Python 后端没有这个接口。 */
    listsLooseMovies: () =>
      ctx.api.get('/loose-movies?limit=1').then(() => true, error => !isUnsupported(error)),

    movies: (params: BrowseMovieParams, signal?: AbortSignal) => {
      const query = toQuery(params, ctx.session.activeLibrary())
      return ctx.api.get<{ movies: Movie[]; total: number }>(`/movies?${query}`, {
        // The page's cache key was the parameter object, and it shared one TTL
        // (120 s) with everything else; the scoped client does the same by default.
        ...(signal ? { signal } : {}),
      })
    },

    coverUrl: (movieId: number) => ctx.media.resolve(`/api/cover/${movieId}`),
  }
}

export type BrowseApi = ReturnType<typeof createBrowseApi>
