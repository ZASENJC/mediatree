// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useLibraryScan } from '../../features/settings/useLibraryScan'
import { api } from '../../sdk/api'
import { ApiError } from '../../sdk/api/errors'
import { useLibrarySearch } from '../../shell/useLibrarySearch'

let root: Root
beforeEach(() => {
  vi.useFakeTimers()
  root = createRoot(document.createElement('div'))
})
afterEach(async () => {
  await act(async () => root.unmount())
  vi.useRealTimers()
  vi.restoreAllMocks()
})

async function render<T>(hook: () => T) {
  const current = { value: undefined as T }
  await act(async () => root.render(createElement(() => {
    current.value = hook()
    return null
  })))
  return current
}
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms) })

describe('搜索', () => {
  const type = (hook: { value: ReturnType<typeof useLibrarySearch> }, value: string) =>
    act(async () => hook.value.inputProps.onChange({ target: { value } } as React.ChangeEvent<HTMLInputElement>))

  it('输入法组词期间不发请求，选定后才搜', async () => {
    const search = vi.spyOn(api, 'search').mockResolvedValue({ movies: [], total: 0 } as never)
    const hook = await render(() => useLibrarySearch(() => {}))
    await act(async () => hook.value.inputProps.onCompositionStart())
    await type(hook, 'fu li lian')
    await advance(1000)
    expect(search).not.toHaveBeenCalled()
    await type(hook, '芙莉莲')
    await act(async () => hook.value.inputProps.onCompositionEnd())
    await advance(1000)
    expect(search.mock.calls.map(call => call[0])).toEqual(['芙莉莲'])
  })

  it('旧的慢响应不会盖掉新结果', async () => {
    const answers = new Map<string, (total: number) => void>()
    vi.spyOn(api, 'search').mockImplementation(text => new Promise(resolve => {
      answers.set(text, total => resolve({ movies: [], total } as never))
    }))
    const hook = await render(() => useLibrarySearch(() => {}))
    await type(hook, 'a')
    await advance(400)
    await type(hook, 'ab')
    await advance(400)
    await act(async () => answers.get('ab')!(2))
    await act(async () => answers.get('a')!(1))
    expect(hook.value.result).toMatchObject({ total: 2, loading: false })
  })
})

describe('重新扫描', () => {
  const ROOT = '/media/Anime'
  let roots: Record<string, { status: string; done: number; total: number }>
  beforeEach(() => {
    roots = { [ROOT]: { status: 'done', done: 9, total: 9 } }
    vi.spyOn(api, 'scanStatusAll').mockImplementation(async () => ({ roots }) as never)
    vi.spyOn(api, 'scanLog').mockResolvedValue({ lines: [], total: 0 } as never)
    vi.spyOn(api, 'clearLibrary').mockResolvedValue({ ok: true } as never)
  })

  it('接口立即返回时，不把上一次的 done 当成这次的结果', async () => {
    vi.spyOn(api, 'scan').mockResolvedValue({ status: 'started' } as never)
    const hook = await render(() => useLibraryScan())
    await act(async () => hook.value.start(ROOT))
    await advance(2100)
    expect(hook.value.scans[ROOT].phase).toBe('running')
    roots[ROOT] = { status: 'scraping', done: 3, total: 10 }
    await advance(2100)
    expect(hook.value.scans[ROOT]).toMatchObject({ phase: 'running', done: 3, total: 10 })
    roots[ROOT] = { status: 'done', done: 10, total: 10 }
    await advance(2100)
    expect(hook.value.scans[ROOT]).toMatchObject({ phase: 'finished', status: 'done', done: 10 })
  })

  it('接口一直占到结束或网关超时，都以状态为准', async () => {
    let failRequest: (error: Error) => void = () => {}
    vi.spyOn(api, 'scan').mockReturnValue(new Promise((_, reject) => { failRequest = reject }) as never)
    const hook = await render(() => useLibraryScan())
    await act(async () => hook.value.start(ROOT))
    roots[ROOT] = { status: 'scanning', done: 0, total: 0 }
    await advance(2100)
    await act(async () => failRequest(new ApiError('HTTP 504', { status: 504 })))
    expect(hook.value.scans[ROOT].phase).toBe('running')
    roots[ROOT] = { status: 'done', done: 10, total: 10 }
    await advance(2100)
    expect(hook.value.scans[ROOT].phase).toBe('finished')
  })

  it('服务端拒绝扫描时显示原因', async () => {
    vi.spyOn(api, 'scan').mockRejectedValue(new ApiError('媒体库不存在', { status: 404 }))
    const hook = await render(() => useLibraryScan())
    await act(async () => hook.value.start(ROOT))
    expect(hook.value.scans[ROOT]).toMatchObject({ phase: 'failed', message: '媒体库不存在' })
  })
})
