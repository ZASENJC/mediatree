import { describe, expect, it } from 'vitest'
import { apiErrorFrom, errorText, isUnavailable, isUnsupported } from '../../sdk/api/errors'

const from = (status: number, body: unknown, headers: Record<string, string> = {}) =>
  apiErrorFrom(new Response(typeof body === 'string' ? body : JSON.stringify(body), { status, headers }))

describe('api errors', () => {
  it('names the unavailable service instead of showing the raw envelope', async () => {
    const module = await from(503, { detail: '模块暂不可用', code: 'module_unavailable', module: 'subtitles' })
    expect(module.message).toBe('“字幕”服务暂时不可用，请稍后再试')
    expect(isUnavailable(module)).toBe(true)
    expect((await from(503, { detail: 'x', code: 'storage_unavailable' })).message).toContain('数据存储')
    expect((await from(503, { detail: 'x', code: 'plugin_unavailable', plugin: 'bangumi' })).message).toContain('bangumi')
  })

  it('keeps the server detail, including the first validation message', async () => {
    expect((await from(400, { detail: '媒体库不存在' })).message).toBe('媒体库不存在')
    expect((await from(422, { detail: [{ msg: 'field required' }] })).message).toBe('field required')
    expect((await from(500, 'plain text')).message).toBe('plain text')
    expect((await from(502, '<html>bad gateway</html>')).message).toBe('HTTP 502')
  })

  it('reads Retry-After and ignores invalid values', async () => {
    expect((await from(429, { detail: '尝试次数过多' }, { 'Retry-After': '30' })).retryAfter).toBe(30)
    expect((await from(429, { detail: 'x' }, { 'Retry-After': 'soon' })).retryAfter).toBe(0)
  })

  it('tells a missing endpoint from an unavailable service', async () => {
    expect(isUnsupported(await from(404, { detail: 'Not Found' }))).toBe(true)
    expect(isUnsupported(await from(503, { code: 'module_unavailable' }))).toBe(false)
    expect(isUnavailable(await from(503, { code: 'admin_lost', detail: 'x' }))).toBe(false)
  })

  it('translates network failures', () => {
    expect(errorText(new TypeError('Failed to fetch'))).toContain('无法连接服务器')
  })
})
