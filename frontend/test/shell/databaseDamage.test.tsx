// @vitest-environment jsdom
import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import Settings from '../../features/settings'
import { api } from '../../sdk/api'
import { errorText } from '../../sdk/api/errors'
import { setDatabaseDamaged } from '../../sdk/databaseDamage'
import { DatabaseDamageBanner } from '../../shell/DatabaseDamageBanner'
import { makeContext } from '../sdk/helpers'

const DETAIL = '数据库已损坏，请在设置的备份里用备份恢复'
const damagedAnswer = () => Response.json({ detail: DETAIL, code: 'database_damaged' }, { status: 503 })
const healthy = () => Response.json({ status: 'ok' })

let root: Root
let element: HTMLElement
/** 按路径回答；没有写的路径按库损坏回答。 */
let answers: Record<string, () => Response>

beforeEach(() => {
  vi.useFakeTimers()
  answers = {}
  vi.stubGlobal('fetch', vi.fn(async (url: string) => (answers[url.split('?')[0]] ?? damagedAnswer)()))
  element = document.body.appendChild(document.createElement('div'))
  root = createRoot(element)
})
afterEach(async () => {
  await act(async () => root.unmount())
  element.remove()
  setDatabaseDamaged(false)
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

const wait = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms) })
const showBanner = async (onRestore = vi.fn()) => {
  await act(async () => root.render(<DatabaseDamageBanner onRestore={onRestore} />))
  await wait()
  return onRestore
}
const banner = () => element.querySelector('[role=alert]')

describe('DIFF-145：数据库损坏的提示', () => {
  it('打开页面时已经损坏：显示提示，按钮去恢复，恢复后自己消失', async () => {
    const onRestore = await showBanner()
    expect(banner()?.textContent).toContain('数据库已损坏')
    await act(async () => banner()!.querySelector('button')!.click())
    expect(onRestore).toHaveBeenCalledOnce()

    answers['/api/health'] = healthy
    await wait(5000)
    expect(banner()).toBeNull()
  })

  it('用着用着损坏：任何一个接口报告后就显示', async () => {
    answers['/api/health'] = healthy
    await showBanner()
    expect(banner()).toBeNull()

    delete answers['/api/health']
    const failure = await act(async () => api.folders().catch((error: unknown) => error))
    expect(banner()).not.toBeNull()
    expect(errorText(failure)).toBe(DETAIL)
  })

  it('首页和浏览页用的接口报告时也显示', async () => {
    answers['/api/health'] = healthy
    await showBanner()
    delete answers['/api/health']
    const { api: featureApi } = makeContext({ fetchImpl: async () => damagedAnswer() }).context
    await act(async () => { await featureApi.get('/folders').catch(() => {}) })
    expect(banner()).not.toBeNull()
  })

  it.each([
    ['存储服务没起来', () => Response.json({ status: 'error', checks: { database: false } }, { status: 503 })],
    ['连不上服务器', () => { throw new TypeError('Failed to fetch') }],
  ])('%s：没有提示时不冒出来，有提示时不提前消失', async (_, answer) => {
    answers['/api/health'] = answer
    await showBanner()
    expect(banner()).toBeNull()
    await act(async () => setDatabaseDamaged(true))
    await wait(5000)
    expect(banner()).not.toBeNull()
  })

  it('“去恢复”打开的设置页，其他接口都失败时也能选备份文件', async () => {
    await act(async () => root.render(<MemoryRouter><Settings search="?tab=data" /></MemoryRouter>))
    await wait()
    expect(document.querySelector('[role=tab][aria-selected=true]')?.textContent).toBe('数据与更新')
    const file = document.querySelector<HTMLInputElement>('#settings-restore-file')
    expect(file?.disabled).toBe(false)
  })
})
