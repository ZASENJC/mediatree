import { useLayoutEffect, useRef, type KeyboardEvent as ReactKeyboardEvent, type RefObject } from 'react'

const FOCUSABLE = 'a[href], button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]'

/** 打开着的弹窗，最上面的在最后；按键只由它处理。 */
const open: HTMLElement[] = []

const reachable = (panel: HTMLElement) =>
  [...panel.querySelectorAll<HTMLElement>(FOCUSABLE)].filter(item => item.tabIndex >= 0 && item.getClientRects().length > 0)

/**
 * 弹窗和菜单共用：打开时焦点进来，Tab 不出去，Esc 关闭，关闭后焦点回到原来的地方。
 * 调用它的组件要和弹窗同时出现、同时消失。要先聚焦某个输入框时给它加 `data-autofocus`；
 * 不能用 `autoFocus`，它先于这里执行，会记不到原来的焦点。
 */
export function useFocusScope(ref: RefObject<HTMLElement | null>, onEscape?: () => void) {
  const escape = useRef(onEscape)
  escape.current = onEscape

  useLayoutEffect(() => {
    const panel = ref.current
    if (!panel) return
    const opener = document.activeElement
    open.push(panel)
    const start = panel.querySelector<HTMLElement>('[data-autofocus]') ?? panel
    start.focus({ preventScroll: true })

    const onKeyDown = (event: KeyboardEvent) => {
      if (open[open.length - 1] !== panel || event.isComposing) return
      if (event.key === 'Escape' && escape.current) {
        event.preventDefault()
        event.stopPropagation()
        escape.current()
      } else if (event.key === 'Tab') {
        const items = reachable(panel)
        const edge = event.shiftKey ? items[0] : items[items.length - 1]
        const active = document.activeElement
        if (items.length > 0 && active !== edge && active !== panel && panel.contains(active)) return
        event.preventDefault()
        ;(event.shiftKey ? items[items.length - 1] : items[0])?.focus()
      }
    }
    document.addEventListener('keydown', onKeyDown, true)
    return () => {
      document.removeEventListener('keydown', onKeyDown, true)
      open.splice(open.indexOf(panel), 1)
      // 用户已经点到别处时不把焦点抢回来。
      if (panel.contains(document.activeElement) && opener instanceof HTMLElement) opener.focus({ preventScroll: true })
    }
  }, [ref])
}

/** 菜单里用上下方向键、Home、End 移动。 */
export function moveInMenu(event: ReactKeyboardEvent<HTMLElement>) {
  const items = [...event.currentTarget.querySelectorAll<HTMLElement>('[role^="menuitem"]')]
  const index = items.indexOf(document.activeElement as HTMLElement)
  const last = items.length - 1
  const target = { ArrowDown: index < last ? index + 1 : 0, ArrowUp: index > 0 ? index - 1 : last, Home: 0, End: last }[event.key]
  if (target === undefined) return
  event.preventDefault()
  items[target]?.focus()
}
