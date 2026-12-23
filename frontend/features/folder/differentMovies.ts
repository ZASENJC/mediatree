import type { Movie } from '../../sdk/api'

type NamedMovie = Pick<Movie, 'title' | 'code' | 'tmdb_type' | 'tmdb_episode' | 'episode_number'>

/** 文件夹里放的是几部不同的电影，而不是同一部作品的各集或各版本（DIFF-122）。 */
export function hasDifferentMovies(movies: NamedMovie[]): boolean {
  const isEpisode = (movie: NamedMovie) =>
    movie.tmdb_type === 'tv' || movie.tmdb_episode != null || movie.episode_number != null
  return !movies.some(isEpisode) && new Set(movies.map(movie => movie.title || movie.code)).size > 1
}
