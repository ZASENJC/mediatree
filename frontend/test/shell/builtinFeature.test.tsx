// @vitest-environment jsdom
import { act, createElement } from 'react'
import { useLocation, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { afterEach, beforeEach, expect, it } from 'vitest'
import type { FeatureContext, MountProps } from '../../sdk/context/types'
import { createBuiltinModule } from '../../shell/modules/builtinFeature'
import { createShellHistory } from '../../shell/modules/history'

let navigate: ReturnType<typeof useNavigate>
let mounts = 0
function Page() {
  navigate = useNavigate()
  const [search] = useSearchParams()
  const { id } = useParams()
  const state = useLocation().state as { from?: string } | null
  return createElement('p', { ref: (node: HTMLElement | null) => { if (node && !node.dataset.seen) { node.dataset.seen = '1'; mounts += 1 } } }, `${id}|${search.get('path') ?? ''}|${state?.from ?? ''}`)
}

const element = document.createElement('div')
const history = createShellHistory()
const module = createBuiltinModule({ id: 'detail', version: '1', routes: ['/detail/:id'], component: Page }, { history })
const props = (id: string, search = '') => ({ params: { id }, search, router: history }) as unknown as MountProps
const show = (id: string, search?: string) => act(async () => { await module.update!(props(id, search)) })

beforeEach(async () => {
  mounts = 0
  history.push('/detail/1')
  await act(async () => { await module.mount!(element, {} as FeatureContext, props('1')) })
})
afterEach(async () => { await act(async () => { await module.dispose!() }) })

it('同一页面换参数（选集、搜索结果、前进后退）时显示新的内容，不重新挂载', async () => {
  expect(element.textContent).toBe('1||')
  await act(async () => navigate('/detail/2', { state: { from: '选集' } }))
  await show('2')
  expect(element.textContent).toBe('2||选集')
  await show('2', '?path=甲')
  expect(element.textContent).toBe('2|甲|选集')
  expect(mounts).toBe(1)
})

it('设置打开时，底下的页面保留自己的地址', async () => {
  await show('1', '?path=甲')
  await act(async () => history.push('/settings'))
  await show('1', '?path=甲')
  expect(element.textContent).toBe('1|甲|')
})
