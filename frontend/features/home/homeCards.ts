import type { FolderNode, Movie } from '../../sdk/api/types'
import type { HomeApi } from './homeApi'
import type { HomeSort } from './runtime'

/** 出场动画按序号错开，超过这个数的卡片一起出现。 */
export const HOME_OPENING_MAX_ITEMS = 48

/** 与 `sdk/sortOptions.ts` 里文件夹页、收藏页用的列表不同，不要合并。 */
export const sortOptions = [
  { key: 'created_desc', label: '最近添加' },
  { key: 'created_asc', label: '最早添加' },
  { key: 'name', label: '名称' },
  { key: 'release_date_desc', label: '发行日期新到旧' },
  { key: 'release_date_asc', label: '发行日期旧到新' },
  { key: 'random', label: '随机' },
]

export function normalizeSortParam(search: string): HomeSort {
  const params = new URLSearchParams(search || '')
  const value = params.get('sort')
  const allowed: HomeSort[] = [
    'name',
    'created_desc',
    'created_asc',
    'release_date_desc',
    'release_date_asc',
    'random',
  ]
  return (allowed as string[]).includes(value || '') ? (value as HomeSort) : 'created_desc'
}

export function sortMovies(movies: Movie[], sort: HomeSort): Movie[] {
  const sorted = [...movies]
  const toTime = (value?: string) => (value ? new Date(value).getTime() || 0 : 0)
  const titleOf = (movie: Movie) =>
    movie.display_title || movie.clean_title || movie.title || movie.code || ''

  if (sort === 'name') {
    sorted.sort((a, b) => titleOf(a).localeCompare(titleOf(b), 'zh-CN'))
  } else if (sort === 'created_desc') {
    sorted.sort((a, b) => toTime(b.created_at) - toTime(a.created_at))
  } else if (sort === 'created_asc') {
    sorted.sort((a, b) => toTime(a.created_at) - toTime(b.created_at))
  } else if (sort === 'release_date_desc') {
    sorted.sort((a, b) => toTime(b.release_date) - toTime(a.release_date))
  } else if (sort === 'release_date_asc') {
    sorted.sort((a, b) => toTime(a.release_date) - toTime(b.release_date))
  } else if (sort === 'random') {
    for (let i = sorted.length - 1; i > 0; i--) {
      const j = Math.floor(Math.random() * (i + 1))
      ;[sorted[i], sorted[j]] = [sorted[j], sorted[i]]
    }
  }

  return sorted
}

export function getHomeFolderCount(node: FolderNode): number {
  return node.video_count ?? node.movie_count
}

export function getFolderLocalKey(node: FolderNode): string {
  return `${node.media_root || ''}::${node.path}`
}

function getYearFromDate(value?: string): string {
  return value?.match(/^(\d{4})/)?.[1] || ''
}

function getYearFromText(value?: string): string {
  const match = value?.match(/(?:^|[^\d])((?:18|19|20)\d{2})(?!\d)/)
  return match?.[1] || ''
}

export function getHomeFolderYear(node: FolderNode): string {
  return (
    getYearFromDate(node.release_date_max) ||
    getYearFromText(node.display_title) ||
    getYearFromText(node.name) ||
    getYearFromDate(node.created_max)
  )
}

export function getHomeFolderTitle(node: FolderNode, showSourceName?: boolean): string {
  return showSourceName ? node.name : node.display_title || node.name
}

export function getHomeFolderWatchState(node: FolderNode, watchedOverride?: boolean) {
  const totalCount = getHomeFolderCount(node)
  const watchedCount =
    watchedOverride === true
      ? totalCount
      : watchedOverride === false
        ? 0
        : Math.max(0, node.watched_count || 0)
  const watchedByCount = totalCount > 0 && watchedCount >= totalCount
  const watched = watchedOverride ?? (!!node.folder_watched || watchedByCount)
  return {
    watched,
    unwatchedCount: watched ? 0 : Math.max(0, totalCount - watchedCount),
  }
}

function getHomeContinueCoverKind(movie: Movie): 'episode-still' | 'continue-snapshot' {
  const isEpisode = movie.tmdb_type === 'tv' || movie.tmdb_episode != null || movie.episode_number != null
  if (isEpisode) return 'episode-still'
  return 'continue-snapshot'
}

export function getHomeContinueTitle(movie: Movie): string {
  return movie.display_title || movie.title || movie.clean_title || movie.code
}

export function getHomeContinueSubtitle(movie: Movie): string {
  const episodeNumber = movie.tmdb_episode ?? movie.episode_number
  if (episodeNumber != null) {
    const seasonPrefix = movie.tmdb_season != null ? `S${movie.tmdb_season}:` : ''
    const episodePrefix = `${seasonPrefix}E${episodeNumber}`
    return movie.episode_title ? `${episodePrefix} - ${movie.episode_title}` : episodePrefix
  }
  const year = getYearFromDate(movie.release_date)
  return year || movie.code
}

export function getHomeContinueCoverSrc(movie: Movie, api: HomeApi): string {
  const coverKind = getHomeContinueCoverKind(movie)
  if (coverKind === 'episode-still') return api.episodeStillUrl(movie.id)
  if (coverKind === 'continue-snapshot') return api.continueCoverUrl(movie.id)
  return api.coverUrl(movie.id)
}

/** `/api/media/` 从媒体根目录算起，而媒体库都是它的直接子目录，所以保留库名和之后的部分。 */
function mediaFileUrl(file: string, mediaRoot: string): string {
  const inside = mediaRoot && file.startsWith(`${mediaRoot}/`)
  const relative = inside ? file.slice(mediaRoot.lastIndexOf('/') + 1) : file
  return `/api/media/${relative.split('/').map(encodeURIComponent).join('/')}`
}

export function folderParams(node: FolderNode): URLSearchParams {
  const params = new URLSearchParams({ path: node.path })
  if (node.media_root) params.set('media_root', node.media_root)
  return params
}

export function getFolderCoverSrc(node: FolderNode, api: HomeApi, version: number): string | null {
  const cover = node.random_cover || node.cover
  if (!cover) return null
  let url: string
  if (cover.startsWith('http://') || cover.startsWith('https://')) url = cover
  else if (cover.startsWith('/api/')) url = api.mediaUrl(cover)
  else url = api.mediaUrl(mediaFileUrl(cover, node.media_root || ''))
  return `${url}${url.includes('?') ? '&' : '?'}v=${version}`
}
