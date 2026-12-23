// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { UpdatePanel } from '../../features/settings/UpdatePanel'
import { switchTarget } from '../../features/settings/updateText'
import { useUpdates } from '../../features/settings/useUpdates'
import { api } from '../../sdk/api'
import { ApiError } from '../../sdk/api/errors'
import type { UpdateCheckResult, UpdateStatus, VersionEntry } from '../../sdk/api/types'

let root: Root
let element: HTMLElement
beforeEach(() => {
  element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
})
afterEach(async () => {
  await act(async () => root.unmount())
  element.remove()
  vi.restoreAllMocks()
})

const entry = (version: string): VersionEntry =>
  ({ version, display_version: version, published_at: '', html_url: '', source: 'github-release', size: 1 })

/** 正在运行应用包 1.1.05，镜像自带 1.1.03。 */
async function open({ rollback = '', note, current = '1.1.05', versions = [] as string[], check, status }: {
  rollback?: string
  status?: Partial<UpdateStatus>
  note?: string
  current?: string
  versions?: string[]
  check?: () => Promise<UpdateCheckResult>
}) {
  const info = { runtime_version: current, current_source: 'app-package' as const, base_version: '1.1.03' }
  vi.spyOn(api, 'getVersion').mockResolvedValue({ version: current, ...info })
  vi.spyOn(api, 'updateStatus').mockResolvedValue({
    status: 'idle', version: '', downloaded: 0, total: 0, message: '', can_rollback: rollback !== '', rollback_version: rollback, rollback_note: note, ...status,
  } satisfies UpdateStatus)
  vi.spyOn(api, 'checkForUpdates').mockImplementation(check ?? (async () =>
    ({ ...info, current_version: current, has_update: false, versions: versions.map(entry) })))
  await act(async () => root.render(createElement(() => createElement(UpdatePanel, { updates: useUpdates() }))))
}
const buttons = () => [...element.querySelectorAll('button')].map(button => button.textContent)
const click = (text: string) =>
  act(async () => [...element.querySelectorAll('button')].find(button => button.textContent === text)!.click())

describe('换回另一个已安装的版本', () => {
  it('目标不在列表的前几项里，按钮也在当前版本旁边', async () => {
    await open({ rollback: '1.1.04', versions: ['1.1.09', '1.1.08', '1.1.07', '1.1.04'] })
    expect(buttons()).toContain('切换到 1.1.04')
    expect(buttons()).not.toContain('回滚此版本')
  })

  it('目标是镜像自带的版本时写明', async () => {
    await open({ rollback: '1.1.03' })
    expect(buttons()).toContain('切换到镜像自带的版本（1.1.03）')
  })

  it.each([
    ['请求失败', () => Promise.reject(new ApiError('bad gateway', { status: 502 }))],
    ['一直没有结果', () => new Promise<UpdateCheckResult>(() => {})],
  ])('连不上 GitHub（%s）时仍显示当前版本，并且能切换', async (_, check) => {
    await open({ rollback: '1.1.04', check })
    expect(element.textContent).toContain('当前版本：1.1.05')
    const ask = vi.spyOn(window, 'confirm').mockReturnValue(true)
    const rollback = vi.spyOn(api, 'rollbackUpdate').mockResolvedValue({ ok: true, version: '1.1.04' })
    await click('切换到 1.1.04')
    expect(ask.mock.calls[0][0]).toBe('切换到 1.1.04？服务会自动重启，媒体库、观看记录和设置都不会变。')
    expect(rollback).toHaveBeenCalledOnce()
  })

  it('重启后版本没有换成：说明仍在运行哪个版本，不再等', async () => {
    await open({ rollback: '1.1.04' })
    vi.spyOn(window, 'confirm').mockReturnValue(true)
    vi.spyOn(api, 'rollbackUpdate').mockResolvedValue({ ok: true, version: '1.1.04' })
    const status = { downloaded: 0, total: 0, message: '', can_rollback: true, rollback_version: '1.1.04' }
    vi.spyOn(api, 'updateStatus')
      .mockResolvedValueOnce({ ...status, status: 'restarting', version: '1.1.04' })
      .mockResolvedValue({ ...status, status: 'success', version: '1.1.05' })
    vi.useFakeTimers()
    try {
      await click('切换到 1.1.04')
      await act(async () => { await vi.advanceTimersByTimeAsync(1500) })
      expect(element.textContent).toContain('服务重启后仍在运行 1.1.05')
      expect(vi.getTimerCount()).toBe(0)
    } finally {
      vi.useRealTimers()
    }
  })

  it('不确认就不切换；切换失败后说明原因，按钮还在', async () => {
    await open({ rollback: '1.1.04' })
    const ask = vi.spyOn(window, 'confirm').mockReturnValue(false)
    const rollback = vi.spyOn(api, 'rollbackUpdate').mockRejectedValue(new Error('磁盘已满'))
    await click('切换到 1.1.04')
    expect(rollback).not.toHaveBeenCalled()
    ask.mockReturnValue(true)
    await click('切换到 1.1.04')
    expect(element.textContent).toContain('切换失败: 磁盘已满')
    expect(buttons()).toContain('切换到 1.1.04')
  })

  it('列表里的按钮按目标新旧写成切换或回滚', async () => {
    await open({ rollback: '1.1.06', versions: ['1.1.06', '1.1.05'] })
    expect(buttons()).toContain('切换到此版本')
    expect(buttons()).not.toContain('回滚此版本')
  })

  it('列表里比当前旧的仍写回滚', async () => {
    await open({ rollback: '1.1.04', versions: ['1.1.05', '1.1.04'] })
    expect(buttons()).toContain('回滚此版本')
    expect(buttons()).not.toContain('切换到此版本')
  })

  it('不能换回去时，在按钮的位置说明原因；有按钮就不显示', async () => {
    const note = '上一个版本 1.1.02 比镜像自带的 1.1.03 旧，不能回滚。'
    await open({ note })
    expect(element.textContent).toContain(note)
    expect(buttons().some(text => text?.startsWith('切换到'))).toBe(false)
    await act(async () => root.render(null))

    await open({ note, rollback: '1.1.04' })
    expect(element.textContent).not.toContain(note)
  })

  it('换了也没有效果的目标不显示', () => {
    const installed = { current_version: '1.1.05', runtime_version: '1.1.05', base_version: '1.1.03' }
    expect(switchTarget('', installed)).toBeNull()
    expect(switchTarget('1.1.05', installed)).toBeNull()
    expect(switchTarget('1.1.02', installed)).toBeNull()
    expect(switchTarget('v1.1.06', installed)?.version).toBe('1.1.06')
    expect(switchTarget('1.1.02', { ...installed, base_version: 'unknown' })?.version).toBe('1.1.02')
  })
})

describe('更新的结果', () => {
  const trial = { status: 'restarting', version: '1.1.05', message: '新版本已经启动，正在确认。', update_type: 'app-package' } as const
  const reload = vi.fn()
  beforeEach(() => {
    reload.mockClear()
    vi.useFakeTimers()
    vi.stubGlobal('location', { ...window.location, reload })
  })
  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })
  const wait = () => act(async () => { await vi.advanceTimersByTimeAsync(1500) })
  const answer = (status: Partial<UpdateStatus>) =>
    vi.spyOn(api, 'updateStatus').mockResolvedValue({ status: 'idle', version: '1.1.05', downloaded: 0, total: 0, message: '', ...status })

  it.each([
    ['应用包', trial],
    ['完整镜像', { ...trial, status: 'verifying', update_type: 'docker-image' } as const],
  ])('%s：打开页面时还没有确认，就接着等，确认之后才刷新', async (_, status) => {
    await open({ status, versions: ['1.1.05'] })
    expect(element.textContent).toContain('正在确认')
    await wait()
    expect(reload).not.toHaveBeenCalled()
    answer({ status: 'success', message: '更新已完成。' })
    await wait()
    expect(reload).toHaveBeenCalledOnce()
  })

  it('没有通过确认、退回了旧版本：说明原因，不再等', async () => {
    await open({ status: trial })
    answer({ status: 'error', message: '新版本 1.1.05 启动失败，已自动退回 1.1.04。' })
    await wait()
    expect(element.textContent).toContain('更新失败: 新版本 1.1.05 启动失败')
    expect(element.textContent!.split('启动失败').length).toBe(2)
    expect(vi.getTimerCount()).toBe(0)
  })

  it('连不上很久之后又连上了，仍然能等到结果', async () => {
    await open({ status: trial })
    vi.spyOn(api, 'updateStatus').mockRejectedValue(new TypeError('Failed to fetch'))
    for (let i = 0; i < 45; i++) await wait()
    expect(element.textContent).toContain('请稍后手动刷新页面')
    answer({ status: 'success', message: '更新已完成。' })
    await wait()
    expect(reload).toHaveBeenCalledOnce()
  })

  it('不在列表里的版本出了问题，也显示出来', async () => {
    const message = '版本 1.1.05 的程序文件已损坏：bin/mt-host。已改用 1.1.04，可以重新安装 1.1.05。'
    await open({ current: '1.1.04', versions: ['1.1.09'], status: { status: 'error', version: '1.1.05', message } })
    expect(element.textContent).toContain(message)
    await act(async () => root.render(null))
    await open({ current: '1.1.04', versions: ['1.1.05'], status: { status: 'error', version: '1.1.05', message } })
    expect(element.textContent!.split(message).length).toBe(2)
  })

  it('成功后只显示还要用户做的事', async () => {
    await open({ status: { status: 'success', version: '1.1.05', message: '更新已完成。请改 Compose 文件。' } })
    expect(element.textContent).toContain('请改 Compose 文件。')
    expect(element.textContent).not.toContain('更新已完成')
  })
})
