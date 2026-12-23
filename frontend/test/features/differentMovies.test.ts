import { describe, expect, it } from 'vitest'
import { hasDifferentMovies } from '../../features/folder/differentMovies'

const movie = (title: string | undefined, extra = {}) => ({ code: title ?? '', title, ...extra })

describe('DIFF-122 文件夹里是不是几部不同的电影', () => {
  it('片名不同的电影是，还没刮削的按文件名区分', () => {
    expect(hasDifferentMovies([movie('盗梦空间', { tmdb_type: 'movie' }), movie('星际穿越')])).toBe(true)
    expect(hasDifferentMovies([{ code: 'Inception 2010' }, { code: 'Interstellar 2014' }])).toBe(true)
  })

  it('同一部电影的几个版本、只有一部、空文件夹都不是', () => {
    expect(hasDifferentMovies([movie('盗梦空间'), movie('盗梦空间')])).toBe(false)
    expect(hasDifferentMovies([movie('盗梦空间')])).toBe(false)
    expect(hasDifferentMovies([])).toBe(false)
  })

  it('剧集各集片名不同也不是', () => {
    expect(hasDifferentMovies([movie('启程', { episode_number: 1 }), movie('归来', { episode_number: 2 })])).toBe(false)
    expect(hasDifferentMovies([movie('启程', { tmdb_type: 'tv' }), movie('归来', { tmdb_type: 'tv' })])).toBe(false)
  })
})
