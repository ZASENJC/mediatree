import { isUnsupported } from './api/errors'
import { platformApi, type Task } from './api/platform'
import { getToken } from './api/session'
import { liveStatus, onLiveEvent, onLiveStatus } from './live'

export interface TaskSnapshot {
  /** `null` 表示还没问到服务器；`false` 表示旧后端没有任务接口。 */
  supported: boolean | null
  tasks: Task[]
}

const POLL_ACTIVE_MS = 3_000
const POLL_IDLE_MS = 20_000
const MAX_TASKS = 50

const ACTIVE_STATES = new Set(['queued', 'running', 'cancelling'])

export function isActiveTask(task: Task): boolean {
  return ACTIVE_STATES.has(task.state)
}

let snapshot: TaskSnapshot = { supported: null, tasks: [] }
const listeners = new Set<() => void>()
let users = 0
let timer = 0
let stopLive: Array<() => void> = []

function publish(next: TaskSnapshot) {
  snapshot = next
  listeners.forEach(listener => listener())
}

/** ULID 按时间有序，新任务在前。 */
const byNewest = (a: Task, b: Task) => (a.id < b.id ? 1 : a.id > b.id ? -1 : 0)

const updatedAt = (task: Task) => new Date(task.updated_at ?? 0).getTime()

/** 事件、列表和操作的响应不一定按顺序到，留下较新的那份；已结束的任务不会再变回进行中。 */
function newer(task: Task): Task {
  const known = snapshot.tasks.find(item => item.id === task.id)
  if (!known) return task
  const stale = isActiveTask(task) === isActiveTask(known)
    ? updatedAt(task) < updatedAt(known)
    : isActiveTask(task)
  return stale ? known : task
}

export function upsertTask(task: Task) {
  const rest = snapshot.tasks.filter(item => item.id !== task.id)
  publish({ supported: true, tasks: [newer(task), ...rest].sort(byNewest).slice(0, MAX_TASKS) })
  // 刚开始的任务要马上改用较密的轮询，不等空闲时排的那一次。
  schedule()
}

function listenLive() {
  if (stopLive.length > 0) return
  stopLive = [
    onLiveEvent('task.updated', data => {
      if (data && typeof (data as Task).id === 'string') upsertTask(data as Task)
    }),
    // 断线期间的更新不会补发，连上后要重新取一次。
    onLiveStatus(status => {
      if (status === 'open') void refreshTasks()
      else schedule()
    }),
  ]
}

function schedule() {
  window.clearTimeout(timer)
  if (users === 0 || snapshot.supported === false || liveStatus() === 'open') return
  timer = window.setTimeout(() => {
    if (document.hidden) schedule()
    else void refreshTasks()
  }, snapshot.tasks.some(isActiveTask) ? POLL_ACTIVE_MS : POLL_IDLE_MS)
}

export async function refreshTasks(): Promise<void> {
  if (!getToken()) return
  try {
    const tasks = await platformApi.tasks(MAX_TASKS)
    if (users === 0) return
    publish({ supported: true, tasks: tasks.map(newer).sort(byNewest) })
    listenLive()
  } catch (error) {
    if (isUnsupported(error)) publish({ supported: false, tasks: [] })
  }
  schedule()
}

/** 应用壳在登录后调用；返回停止函数。 */
export function watchTasks(): () => void {
  users += 1
  if (users === 1) void refreshTasks()
  return () => {
    users -= 1
    if (users > 0) return
    window.clearTimeout(timer)
    stopLive.forEach(stop => stop())
    stopLive = []
    publish({ supported: null, tasks: [] })
  }
}

export function subscribeTasks(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function taskSnapshot(): TaskSnapshot {
  return snapshot
}
