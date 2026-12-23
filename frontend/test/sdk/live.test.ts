// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { liveStatus, onLiveEvent } from '../../sdk/live'
import { isActiveTask, subscribeTasks, taskSnapshot, watchTasks } from '../../sdk/tasks'
import { setToken } from '../../sdk/api/session'

const encoder = new TextEncoder()
let stream: ReadableStreamDefaultController<Uint8Array> | null
let eventsStatus: number
let tasksReply: { status: number; body: unknown }
let connects: number
let tasksCalls: number

const push = (text: string) => stream!.enqueue(encoder.encode(text))
const task = (id: string, state: string, done = 0) => ({ id, kind: 'scan', state, progress: { done, total: 10 }, created_at: 1 })

beforeEach(() => {
  localStorage.clear()
  localStorage.setItem('mediatree_token', 't')
  stream = null
  eventsStatus = 200
  tasksReply = { status: 200, body: { tasks: [task('01A', 'done')] } }
  connects = 0
  tasksCalls = 0
  vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
    if (url.startsWith('/api/tasks')) {
      tasksCalls += 1
      return new Response(JSON.stringify(tasksReply.body), { status: tasksReply.status })
    }
    connects += 1
    if (eventsStatus !== 200) return new Response('{}', { status: eventsStatus })
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        stream = controller
        init.signal?.addEventListener('abort', () => {
          try { controller.error(new DOMException('Aborted', 'AbortError')) } catch {}
        })
      },
    })
    return new Response(body, { status: 200 })
  })
})

afterEach(() => {
  setToken('')
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('live events', () => {
  it('parses NDJSON across chunk boundaries and ignores heartbeats', async () => {
    const seen: unknown[] = []
    const stop = onLiveEvent('module.state_changed', data => seen.push(data))
    await vi.waitFor(() => expect(liveStatus()).toBe('open'))
    push('\n{"type":"module.state_ch')
    push('anged","data":{"id":"scan"}}\n\nnot json\n{"type":"other","data":1}\n')
    await vi.waitFor(() => expect(seen).toEqual([{ id: 'scan' }]))
    stop()
    expect(liveStatus()).toBe('off')
  })

  it('stops asking a backend without the endpoint', async () => {
    eventsStatus = 404
    const stop = onLiveEvent('task.updated', () => {})
    await vi.waitFor(() => expect(liveStatus()).toBe('unsupported'))
    const stopSecond = onLiveEvent('scan.completed', () => {})
    expect(connects).toBe(1)
    stopSecond()
    stop()
  })

  it('reconnects after the stream ends', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const stop = onLiveEvent('task.updated', () => {})
    await vi.waitFor(() => expect(liveStatus()).toBe('open'))
    stream!.close()
    await vi.waitFor(() => expect(liveStatus()).toBe('connecting'))
    await vi.advanceTimersByTimeAsync(1100)
    await vi.waitFor(() => expect(liveStatus()).toBe('open'))
    expect(connects).toBe(2)
    stop()
  })
})

describe('task store', () => {
  it('merges pushed updates into the list, newest first', async () => {
    const stop = watchTasks()
    await vi.waitFor(() => expect(taskSnapshot().supported).toBe(true))
    await vi.waitFor(() => expect(liveStatus()).toBe('open'))
    const changed = vi.fn()
    const unsubscribe = subscribeTasks(changed)
    push(`${JSON.stringify({ type: 'task.updated', data: task('01B', 'running', 3) })}\n`)
    await vi.waitFor(() => expect(taskSnapshot().tasks.map(item => item.id)).toEqual(['01B', '01A']))
    expect(taskSnapshot().tasks.filter(isActiveTask)).toHaveLength(1)
    expect(changed).toHaveBeenCalled()
    unsubscribe()
    stop()
    expect(taskSnapshot()).toEqual({ supported: null, tasks: [] })
  })

  it('hides itself on the old backend without logging out', async () => {
    tasksReply = { status: 404, body: { detail: 'Not Found' } }
    const stop = watchTasks()
    await vi.waitFor(() => expect(taskSnapshot().supported).toBe(false))
    expect(connects).toBe(0)
    expect(localStorage.getItem('mediatree_token')).toBe('t')
    stop()
  })

  it('polls while the stream is unavailable', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    eventsStatus = 404
    tasksReply.body = { tasks: [task('01A', 'running')] }
    const stop = watchTasks()
    await vi.waitFor(() => expect(liveStatus()).toBe('unsupported'))
    const before = tasksCalls
    await vi.advanceTimersByTimeAsync(3100)
    expect(tasksCalls).toBeGreaterThan(before)
    stop()
  })
})
