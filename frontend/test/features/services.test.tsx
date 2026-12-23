// @vitest-environment jsdom
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { ServicesPanel } from '../../features/settings/ServicesPanel'
import { platformApi, type ServiceModule } from '../../sdk/api/platform'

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

async function open(state: string, change: Partial<ServiceModule> = {}) {
  const modules = [{ id: 'metadata', kind: 'service', version: '1', state, healthy: false, last_error: '进程启动后立即退出', ...change }]
  vi.spyOn(platformApi, 'modules').mockResolvedValue(modules)
  await act(async () => root.render(createElement(ServicesPanel, { initial: modules })))
}
const buttons = () => [...element.querySelectorAll('button')].map(button => button.textContent)

it('主动停用的服务：灰色“已停用”，不算需要留意，不显示错误', async () => {
  await open('stopped')
  expect(element.textContent).toContain('已停用')
  expect(element.textContent).toContain('所有服务运行正常')
  expect(element.textContent).not.toContain('进程启动后立即退出')
  expect(buttons()).toEqual(['启用'])
})

it('反复失败后停下的服务：写明错误，算需要留意，点“启用”恢复', async () => {
  const control = vi.spyOn(platformApi, 'controlModule').mockResolvedValue({ ok: true })
  await open('disabled', { needs_operator: true })
  expect(element.textContent).toContain('反复出错，已停下')
  expect(element.textContent).toContain('进程启动后立即退出')
  expect(element.textContent).toContain('有 1 项服务需要留意')
  expect(buttons()).toEqual(['启用'])
  await act(async () => element.querySelector('button')!.click())
  expect(control).toHaveBeenCalledExactlyOnceWith('metadata', 'enable')
})

it('还在自动重试的服务可以重启或停用', async () => {
  await open('crashloop')
  expect(element.textContent).toContain('反复出错，正在重试')
  expect(buttons()).toEqual(['重启', '停用'])
})
