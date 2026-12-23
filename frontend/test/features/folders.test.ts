import { describe, expect, it } from 'vitest'
import type { FolderNode } from '../../sdk/api/types'
import { hasDifferentMovies, hasRootFolder, replaceRootFolder } from '../../sdk/folders'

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

describe('DIFF-122 名叫“.”的文件夹', () => {
  const node = (name: string, children?: unknown[]) => ({ name, path: name, display_title: '沙丘', children }) as unknown as FolderNode
  const names = (nodes: FolderNode[]): unknown[] => nodes.map(item => (item.children ? [item.name, names(item.children)] : item.name))
  const nested = [node('.'), node('电影', [node('.'), node('合集')])]

  it('能单独列出这些影片时去掉，在下一层也一样', () => {
    expect(names(replaceRootFolder(nested, false))).toEqual([['电影', ['合集']]])
  })

  it('不能时换成看得懂的名字，不用里面某部影片的片名', () => {
    const [root, folder] = replaceRootFolder(nested, true)
    expect(root).toMatchObject({ name: '未归入文件夹的影片', display_title: '未归入文件夹的影片', path: '.' })
    expect(names([folder])).toEqual([['电影', ['未归入文件夹的影片', '合集']]])
    expect(folder.display_title).toBe('沙丘')
  })

  it('知道有没有这个文件夹', () => {
    expect(hasRootFolder([node('电影', [node('.')])])).toBe(true)
    expect(hasRootFolder([node('电影')])).toBe(false)
  })
})
