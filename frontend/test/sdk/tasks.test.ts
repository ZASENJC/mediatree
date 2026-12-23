// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { platformApi, type Task, type TaskState } from '../../sdk/api/platform'
import { setToken } from '../../sdk/api/session'
import { refreshTasks, taskSnapshot, upsertTask, watchTasks } from '../../sdk/tasks'

const task = (state: TaskState, second: number): Task => ({
  id: '01A', kind: 'backup', state, created_at: '2026-12-23T00:00:00Z', updated_at: `2026-12-23T00:00:0${second}.000Z`,
})
const state = () => taskSnapshot().tasks.map(item => item.state)

let stop = () => {}
beforeEach(() => {
  setToken('t')
  vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 404 })))
  vi.spyOn(platformApi, 'tasks').mockResolvedValue([])
  stop = watchTasks()
})
afterEach(() => {
  stop()
  setToken('')
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('同一个任务的状态先后到达', () => {
  it.each([
    ['响应先到', [task('queued', 1), task('done', 2)]],
    ['完成事件先到', [task('done', 2), task('queued', 1)]],
    ['取消的响应比取消完成的事件晚到', [task('running', 1), task('cancelled', 3), task('cancelling', 2)]],
    ['时间相同，也不退回未结束', [task('done', 1), task('queued', 1)]],
  ])('%s：都显示已结束', (_, arrivals) => {
    arrivals.forEach(upsertTask)
    expect(isFinished(state())).toBe(true)
  })

  it('都在进行中时，不用更旧的进度盖住新的', () => {
    upsertTask(task('cancelling', 3))
    upsertTask(task('running', 2))
    expect(state()).toEqual(['cancelling'])
    upsertTask(task('running', 4))
    expect(state()).toEqual(['running'])
  })

  it('取列表期间任务完成了：列表里的旧状态不算', async () => {
    vi.mocked(platformApi.tasks).mockImplementation(async () => {
      upsertTask(task('done', 2))
      return [task('running', 1)]
    })
    await refreshTasks()
    expect(state()).toEqual(['done'])
  })
})

const isFinished = (states: TaskState[]) => states.length === 1 && ['done', 'cancelled'].includes(states[0])
