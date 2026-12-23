import { useRef, type HTMLAttributes } from 'react'
import { useFocusScope } from '../sdk/useFocusScope'

/** 弹窗的面板：读屏能认出是对话框，焦点留在里面。不给 `onClose` 就不能用 Esc 关闭。 */
export function ModalPanel({ onClose, className = '', ...props }: HTMLAttributes<HTMLDivElement> & { onClose?: () => void }) {
  const ref = useRef<HTMLDivElement>(null)
  useFocusScope(ref, onClose)
  return <div ref={ref} role="dialog" aria-modal="true" tabIndex={-1} className={`outline-none ${className}`} {...props} />
}
