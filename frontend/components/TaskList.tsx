import { useState } from 'react'
import { errorText } from '../sdk/api/errors'
import { platformApi, type Task } from '../sdk/api/platform'
import { isActiveTask, upsertTask } from '../sdk/tasks'
import { formatTime } from '../sdk/time'
import { showToast } from '../shell/toast'

const KIND_LABELS: Record<string, string> = {
  scan: '扫描',
  scrape: '刮削',
  backup: '备份',
  restore: '恢复',
  update: '更新',
  'plugin-install': '安装插件',
}

const TRIGGER_LABELS: Record<string, string> = {
  manual: '手动',
  watcher: '文件变化',
  startup: '启动时',
  schedule: '定时',
}

const STATE_LABELS: Record<Task['state'], string> = {
  queued: '排队中',
  running: '进行中',
  cancelling: '正在取消',
  cancelled: '已取消',
  done: '已完成',
  failed: '失败',
  interrupted: '已中断',
}

export function taskTitle(task: Task): string {
  // 只有媒体库路径和插件名对用户有意义，别的 scope 是内部标识。
  const scope = task.kind === 'plugin-install' || task.scope?.includes('/') ? task.scope : ''
  const target = (scope || '').split('/').filter(Boolean).pop()
  const kind = KIND_LABELS[task.kind] ?? task.kind
  return target ? `${kind} · ${target}` : kind
}

export function taskError(task: Task): string {
  const { error } = task
  if (typeof error === 'string') return error
  const detail = error as { message?: unknown; detail?: unknown } | null | undefined
  return String(detail?.message ?? detail?.detail ?? '')
}

/** 任务做完了，但有几件事要告诉用户，例如某个来源出过错。 */
export function taskNotes(task: Task): string[] {
  const errors = task.result?.errors
  if (!Array.isArray(errors)) return []
  return errors
    .filter(item => typeof item?.message === 'string')
    .map(item => (item.count > 1 ? `${item.message}（${item.count} 次）` : item.message))
}

function stateClass(state: Task['state']): string {
  if (state === 'done') return 'text-apple-mint'
  if (state === 'failed') return 'text-red-400'
  if (state === 'interrupted') return 'text-apple-yellow'
  return 'text-gray-400'
}

function TaskProgressBar({ task }: { task: Task }) {
  const done = task.progress?.done ?? 0
  const total = task.progress?.total ?? 0
  if (total <= 0) {
    return (
      <div className="mt-2 h-1.5 overflow-hidden rounded-full bg-white/10">
        <div className="h-full w-1/3 rounded-full bg-apple-blue animate-indeterminate-bar" />
      </div>
    )
  }
  const percent = Math.max(2, Math.min(100, (done / total) * 100))
  return (
    <div className="mt-2 h-1.5 overflow-hidden rounded-full bg-white/10" role="progressbar" aria-valuenow={Math.round(percent)} aria-valuemin={0} aria-valuemax={100}>
      <div className="h-full rounded-full bg-apple-blue transition-all duration-500" style={{ width: `${percent}%` }} />
    </div>
  )
}

function TaskRow({ task }: { task: Task }) {
  const [cancelling, setCancelling] = useState(false)
  const active = isActiveTask(task)
  const { done = 0, total = 0, failed = 0, skipped = 0 } = task.progress ?? {}
  const stopping = cancelling || task.state === 'cancelling' || task.cancel_requested

  const cancel = async () => {
    setCancelling(true)
    try {
      upsertTask(await platformApi.cancelTask(task.id))
    } catch (error) {
      showToast(errorText(error, '取消失败'))
    }
    setCancelling(false)
  }

  const facts = [
    total > 0 ? `${done}/${total}` : '',
    failed > 0 ? `失败 ${failed}` : '',
    skipped > 0 ? `跳过 ${skipped}` : '',
    task.trigger ? TRIGGER_LABELS[task.trigger] ?? '' : '',
    formatTime(task.finished_at ?? task.created_at, ''),
  ].filter(Boolean)
  const message = taskError(task)

  return (
    <li className="rounded-2xl border border-white/10 bg-white/[0.05] px-3 py-2.5" data-task-state={task.state}>
      <div className="flex items-center justify-between gap-3">
        <p className="min-w-0 truncate text-sm font-medium text-white">{taskTitle(task)}</p>
        {active ? (
          <button
            type="button"
            onClick={cancel}
            disabled={stopping}
            className="glass-button shrink-0 px-2.5 py-1 text-xs disabled:opacity-50"
          >
            {stopping ? '正在取消' : '取消'}
          </button>
        ) : (
          <span className={`shrink-0 text-xs ${stateClass(task.state)}`}>{STATE_LABELS[task.state] ?? task.state}</span>
        )}
      </div>
      <p className="mt-0.5 truncate text-xs text-gray-500">
        {active && `${STATE_LABELS[task.state]} · `}{facts.join(' · ')}
      </p>
      {active && task.state !== 'queued' && <TaskProgressBar task={task} />}
      {message && <p className="mt-1.5 break-words text-xs text-red-400">{message}</p>}
      {taskNotes(task).map(note => (
        <p key={note} className="mt-1.5 break-words text-xs text-amber-200">{note}</p>
      ))}
    </li>
  )
}

export function TaskList({ tasks, limit }: { tasks: Task[]; limit?: number }) {
  const active = tasks.filter(isActiveTask)
  const finished = tasks.filter(task => !isActiveTask(task))
  const visible = [...active, ...finished].slice(0, limit ? Math.max(limit, active.length) : undefined)
  if (visible.length === 0) {
    return <p className="py-4 text-center text-sm text-gray-500">最近没有任务</p>
  }
  return (
    <ul className="space-y-2">
      {visible.map(task => <TaskRow key={task.id} task={task} />)}
    </ul>
  )
}
