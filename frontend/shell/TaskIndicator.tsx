import { useEffect, useRef, type RefObject } from 'react'
import { createPortal } from 'react-dom'
import { TaskList } from '../components/TaskList'
import type { Task } from '../sdk/api/platform'
import { useFocusScope } from '../sdk/useFocusScope'

/** 顶栏的任务提示：只在有任务运行（或面板还开着）时出现。手机顶栏放不下，入口在"更多导航"里。 */
export function TaskIndicator({ tasks, activeCount, open, onOpenChange: setOpen }: {
  tasks: Task[]
  activeCount: number
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const buttonRef = useRef<HTMLButtonElement | null>(null)
  const panelRef = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    if (!open) return
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node
      if (!panelRef.current?.contains(target) && !buttonRef.current?.contains(target)) setOpen(false)
    }
    document.addEventListener('pointerdown', onPointerDown, true)
    return () => document.removeEventListener('pointerdown', onPointerDown, true)
  }, [open, setOpen])

  if (activeCount === 0 && !open) return null
  return (
    <>
      <span className="hidden sm:contents">
        <button
          ref={buttonRef}
          type="button"
          onClick={() => setOpen(!open)}
          className="topbar-icon-button relative inline-flex text-white hover:bg-white/10"
          aria-label={`任务中心，${activeCount} 个任务进行中`}
          aria-expanded={open}
          title="任务中心"
        >
          <span className={`h-3.5 w-3.5 rounded-full border-2 border-white/70 ${activeCount > 0 ? 'animate-spin border-t-transparent' : ''}`} />
        </button>
      </span>
      {open && createPortal(
        <TaskPanel panelRef={panelRef} tasks={tasks} onClose={() => setOpen(false)} />,
        document.body,
      )}
    </>
  )
}

function TaskPanel({ panelRef, tasks, onClose }: { panelRef: RefObject<HTMLDivElement>; tasks: Task[]; onClose: () => void }) {
  useFocusScope(panelRef, onClose)
  return (
    <div
      ref={panelRef}
      role="dialog"
      aria-label="任务中心"
      tabIndex={-1}
      className="glass-popover fixed inset-x-3 top-20 z-[60] max-h-[70dvh] overflow-y-auto p-3 outline-none sm:inset-x-auto sm:right-6 sm:top-28 sm:w-96"
    >
      <h2 className="mb-2 px-1 text-sm font-semibold text-white">任务中心</h2>
      <TaskList tasks={tasks} limit={6} />
    </div>
  )
}
