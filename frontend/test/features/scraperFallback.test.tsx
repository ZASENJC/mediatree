import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it } from 'vitest'
import { TaskList } from '../../components/TaskList'
import { ScraperFallback } from '../../features/settings/settingsUi'
import type { Task } from '../../sdk/api/platform'
import type { LibrarySetting, ScraperPlugin } from '../../sdk/api/types'

const text = (element: Parameters<typeof renderToStaticMarkup>[0]) =>
  renderToStaticMarkup(element).replace(/<[^>]+>/g, '')

const setting: LibrarySetting = { media_root: '/media/a', scraper: 'auto', tmdb_key: '', enabled: 1 }
const plugin = { name: 'oldsite', label: '旧站点', error: '需要迁移到 Wasm 插件' } as ScraperPlugin

// DIFF-014、DIFF-064
it('媒体库写明原来的刮削器不能用', () => {
  const shown = (from?: string) => text(createElement(ScraperFallback, {
    setting: { ...setting, scraper_fallback_from: from }, plugins: [plugin], options: [],
  }))
  expect(shown('oldsite')).toContain('原来选的刮削器“旧站点”不能用了，现在改用“自动”。需要迁移到 Wasm 插件。')
  expect(shown('bangumi')).toContain('原来选的刮削器“Bangumi”不能用了，现在改用“自动”。影片')
  expect(shown()).toBe('')
})

it('做完的任务列出要告诉用户的事', () => {
  const task = {
    id: '1', kind: 'scrape', state: 'done', scope: 'library:/media/a',
    result: { errors: [{ message: '“旧站点”需要按新格式重写', count: 1 }, { message: 'TMDB 无法连接', count: 3 }] },
  } as unknown as Task
  const shown = text(createElement(TaskList, { tasks: [task] }))
  expect(shown).toContain('“旧站点”需要按新格式重写')
  expect(shown).toContain('TMDB 无法连接（3 次）')
})
