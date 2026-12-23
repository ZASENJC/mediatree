import type { FolderNode, Movie } from './api/types'

/** 后端把直接放在媒体库根目录的影片归在名叫“.”的文件夹里。 */
export const ROOT_FOLDER = '.'
export const ROOT_FOLDER_TITLE = '未归入文件夹的影片'

export const hasRootFolder = (nodes: FolderNode[]): boolean =>
  nodes.some(node => node.name === ROOT_FOLDER || hasRootFolder(node.children ?? []))

/** 去掉“.”，或者保留它并换成看得懂的名字。没有指定媒体库时它可能在下一层。 */
export function replaceRootFolder(nodes: FolderNode[], keep: boolean): FolderNode[] {
  return nodes
    .filter(node => keep || node.name !== ROOT_FOLDER)
    .map(node => ({
      ...node,
      ...(node.name === ROOT_FOLDER && { name: ROOT_FOLDER_TITLE, display_title: ROOT_FOLDER_TITLE }),
      children: node.children && replaceRootFolder(node.children, keep),
    }))
}

export const isEpisode = (movie: Pick<Movie, 'tmdb_type' | 'tmdb_episode' | 'episode_number'>) =>
  movie.tmdb_type === 'tv' || movie.tmdb_episode != null || movie.episode_number != null

type NamedMovie = Pick<Movie, 'title' | 'code' | 'tmdb_type' | 'tmdb_episode' | 'episode_number'>

/** 文件夹里放的是几部不同的电影，而不是同一部作品的各集或各版本（DIFF-122）。 */
export const hasDifferentMovies = (movies: NamedMovie[]): boolean =>
  !movies.some(isEpisode) && new Set(movies.map(movie => movie.title || movie.code)).size > 1
