// @vitest-environment jsdom
import { act, createElement, type FunctionComponent } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { AutoBackupPanel } from '../../features/settings/AutoBackupPanel'
import { BackupPanel } from '../../features/settings/BackupPanel'
import { api } from '../../sdk/api'
import { platformApi, type RestoreResult } from '../../sdk/api/platform'

let root: Root
let element: HTMLElement
beforeEach(() => {
  // 不让页面真的刷新。
  vi.useFakeTimers()
  vi.spyOn(window, 'confirm').mockReturnValue(true)
  vi.spyOn(platformApi, 'backups').mockResolvedValue({ backups: [{ name: 'a.db', size: 1, created_at: 0 }] })
  vi.spyOn(platformApi, 'backupSchedule').mockResolvedValue({ enabled: false, interval_hours: 24, keep: 7, last_run: null, last_error: null, next_run: null })
  element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
})
afterEach(async () => {
  await act(async () => root.unmount())
  element.remove()
  vi.useRealTimers()
  vi.restoreAllMocks()
})

const button = (text: string) => [...element.querySelectorAll('button')].find(item => item.textContent === text)
const open = (panel: FunctionComponent) => act(async () => root.render(createElement(panel)))

async function upload(result: RestoreResult) {
  vi.spyOn(api, 'restoreBackupFile').mockResolvedValue(result)
  await open(BackupPanel)
  const input = element.querySelector<HTMLInputElement>('input[type=file]')!
  Object.defineProperty(input, 'files', { value: [new File(['x'], 'old.db')] })
  await act(async () => { input.dispatchEvent(new Event('change', { bubbles: true })) })
}
async function fromServer(result: RestoreResult) {
  vi.spyOn(platformApi, 'restoreBackup').mockResolvedValue(result)
  await open(AutoBackupPanel)
  await act(async () => button('恢复')!.click())
}

describe.each([['上传恢复', upload], ['用服务器上的备份恢复', fromServer]])('%s', (_name, restore) => {
  const shown = () => element.querySelector('[role=status]')?.textContent

  it('有说明时照原文显示，等用户点了再刷新', async () => {
    await restore({ ok: true, orphan_count: 4, notice: '原文件留在 damaged-1 文件夹里，可以手动删除' })
    expect(shown()).toBe('恢复成功。原文件留在 damaged-1 文件夹里，可以手动删除。')
    expect(button('知道了，刷新页面')).toBeDefined()
    expect(vi.getTimerCount()).toBe(0)
  })

  it('没有说明时和以前一样', async () => {
    await restore({ ok: true, orphan_count: 0 })
    expect(shown()).toBe('恢复成功，即将刷新页面...')
    expect(button('知道了，刷新页面')).toBeUndefined()
    expect(vi.getTimerCount()).toBe(1)
  })
})
