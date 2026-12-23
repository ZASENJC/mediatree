// @vitest-environment jsdom
import { act, createElement, StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { describe, expect, it } from 'vitest'
import { createLifetime } from '../../sdk/context/lifetime'
import type { FeatureContext, MountProps } from '../../sdk/context/types'
import type { FeatureDescriptor, RawFeatureModule } from '../../shell/modules/descriptor'
import { FeatureMountPoint } from '../../shell/modules/FeatureMountPoint'
import { FeatureRuntime } from '../../shell/modules/runtime'

const descriptor: FeatureDescriptor = {
  id: 'detail', version: '1', kind: 'frontend-feature', source: 'builtin', entry: 'builtin:detail', css: [], routes: ['/detail/:id'], requires_api: [],
}

function harness() {
  let live = 0
  let release = () => {}
  let gate: Promise<void> | null = null
  const runtime = new FeatureRuntime({
    loader: {
      load: async () => {
        await gate
        let host: HTMLElement
        const show = (props: MountProps) => { host.textContent = `id=${props.params.id}` }
        return {
          id: 'detail', version: '1', sdk: '1', routes: [],
          mount: (el: HTMLElement, _ctx: unknown, props: MountProps) => { live += 1; host = el; show(props) },
          update: show,
          dispose: () => { live -= 1 },
        } as unknown as RawFeatureModule
      },
    },
    createContext: () => ({ lifetime: createLifetime('test') }) as unknown as FeatureContext,
  })
  const element = document.createElement('div')
  const root = createRoot(element)
  const render = (id: string | null, key = 'a') => act(async () => {
    root.render(createElement(StrictMode, null, id && createElement(FeatureMountPoint, {
      key, featureId: 'detail', descriptor, runtime, props: { params: { id }, search: '' }, active: true,
    })))
  })
  return {
    element, render, live: () => live,
    slowLoad: () => { gate = new Promise(resolve => { release = resolve }) },
    finishLoad: () => act(async () => { release(); await gate }),
  }
}

describe('FeatureMountPoint 离开与返回', () => {
  it('离开路由时卸载页面，返回时重新显示', async () => {
    const page = harness()
    await page.render('1')
    expect(page.element.textContent).toBe('id=1')
    await page.render(null)
    expect(page.live()).toBe(0)
    await page.render('1')
    expect(page.element.textContent).toBe('id=1')
    expect(page.live()).toBe(1)
  })

  it('同一页面换挂载点（切换媒体库）后显示在新位置，旧的已卸载', async () => {
    const page = harness()
    await page.render('1', 'a')
    await page.render('2', 'b')
    expect(page.element.textContent).toBe('id=2')
    expect(page.live()).toBe(1)
  })

  it('加载期间参数变了，显示的是最新的', async () => {
    const page = harness()
    page.slowLoad()
    await page.render('1')
    await page.render('2')
    await page.finishLoad()
    expect(page.element.textContent).toBe('id=2')
  })

  it('加载期间就离开，不留下页面', async () => {
    const page = harness()
    page.slowLoad()
    await page.render('1')
    await page.render(null)
    await page.finishLoad()
    expect(page.live()).toBe(0)
  })
})
