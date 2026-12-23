// @vitest-environment jsdom
import { act, useState } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import ContextMenu from '../../components/ContextMenu'
import EditModal from '../../components/EditModal'
import { ModalPanel } from '../../components/ModalPanel'
import type { Movie } from '../../sdk/api'

let root: Root
let element: HTMLElement
beforeEach(() => {
  // jsdom 不排版，元素都当作看得见。
  vi.spyOn(HTMLElement.prototype, 'getClientRects').mockReturnValue([{}] as unknown as DOMRectList)
  element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
})
afterEach(async () => {
  await act(async () => root.unmount())
  element.remove()
  vi.restoreAllMocks()
})

const press = (key: string, init: KeyboardEventInit = {}) => act(async () => {
  document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }))
})
const focused = () => document.activeElement as HTMLElement
const byText = (text: string) => [...document.querySelectorAll('button')].find(button => button.textContent === text)!

function Page() {
  const [menu, setMenu] = useState(false)
  const [edit, setEdit] = useState(false)
  const [nested, setNested] = useState(false)
  return (
    <>
      <button onClick={() => setMenu(true)}>卡片</button>
      {menu && <ContextMenu x={0} y={0} onClose={() => setMenu(false)} items={[
        { label: '编辑信息', onClick: () => setEdit(true) },
        { label: '删除', onClick() {} },
      ]} />}
      {edit && (
        <ModalPanel aria-label="外层" onClose={() => setEdit(false)}>
          <button onClick={() => setNested(true)}>第一个</button>
          <button>最后一个</button>
          {nested && <ModalPanel aria-label="里层" onClose={() => setNested(false)}><input data-autofocus /></ModalPanel>}
        </ModalPanel>
      )}
    </>
  )
}

it('从菜单打开弹窗：焦点依次进入，关闭后回到最初的按钮', async () => {
  await act(async () => root.render(<Page />))
  byText('卡片').focus()
  await act(async () => byText('卡片').click())
  expect(focused().textContent).toBe('编辑信息')
  await press('ArrowDown')
  expect(focused().textContent).toBe('删除')
  await press('ArrowDown')
  await act(async () => focused().click())
  expect(document.querySelector('[role=menu]')).toBeNull()

  const dialog = document.querySelector<HTMLElement>('[role=dialog]')!
  expect(focused()).toBe(dialog)
  await press('Tab')
  expect(focused().textContent).toBe('第一个')
  await press('Tab', { shiftKey: true })
  expect(focused().textContent).toBe('最后一个')
  await press('Tab')
  expect(focused().textContent).toBe('第一个')

  // Esc 只关最上面的一层；正在用输入法选字时不算。
  await act(async () => byText('第一个').click())
  expect(focused().tagName).toBe('INPUT')
  await press('Escape', { isComposing: true })
  expect(document.querySelectorAll('[role=dialog]')).toHaveLength(2)
  await press('Escape')
  expect(document.querySelectorAll('[role=dialog]')).toHaveLength(1)
  expect(focused().textContent).toBe('第一个')
  await press('Escape')
  expect(document.querySelector('[role=dialog]')).toBeNull()
  expect(focused().textContent).toBe('卡片')
})

it('菜单按 Esc 关闭，焦点回到打开它的地方', async () => {
  await act(async () => root.render(<Page />))
  byText('卡片').focus()
  await act(async () => byText('卡片').click())
  await press('Escape')
  expect(document.querySelector('[role=menu]')).toBeNull()
  expect(focused().textContent).toBe('卡片')
})

it('编辑窗口的输入框都有名字', async () => {
  const movie = { id: 1, title: '甲', code: 'A-1' } as unknown as Movie
  await act(async () => root.render(<EditModal movie={movie} onClose={() => {}} onSaved={() => {}} />))
  const names = [...document.querySelectorAll<HTMLInputElement>('[role=dialog] input')].map(input => input.labels?.[0]?.textContent)
  expect(names).toEqual(['标题', '番号/标识', '演员', '发行日', '时长(分钟)'])
})
