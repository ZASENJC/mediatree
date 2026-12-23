/**
 * DIFF-061: `cast` / `crew` differ per endpoint and the SDK must not normalise
 * them at the transport layer. `staffList()` is the explicit converter; these
 * tests pin both wire forms so a future "clean-up" that starts decoding in the
 * backend or the client is caught here.
 */
import { describe, expect, it } from 'vitest'
import { staffList } from '../../sdk/api/staff'
import type { MovieDetail, MovieListItem } from '../../sdk/api/types'

describe('staffList — both wire shapes', () => {
  it('parses the raw JSON string a list endpoint returns', () => {
    // Exactly what /api/movies put on the wire (A6 corpus, DIFF-061).
    const raw = '[{"name": "基努·里维斯", "character": "Neo", "person_id": "6384"}]'
    expect(staffList(raw)).toEqual([{ name: '基努·里维斯', character: 'Neo', person_id: '6384' }])
  })

  it('passes the already-parsed array of a detail response through', () => {
    const parsed = [{ name: 'Keanu Reeves', character: 'Neo' }]
    expect(staffList(parsed)).toEqual(parsed)
  })

  it('returns [] for the folder/specials empty array and for every empty form', () => {
    expect(staffList([])).toEqual([])
    expect(staffList('')).toEqual([])
    expect(staffList('[]')).toEqual([])
    expect(staffList(null)).toEqual([])
    expect(staffList(undefined)).toEqual([])
  })

  it('returns [] instead of throwing on malformed JSON', () => {
    expect(staffList('{not json')).toEqual([])
    expect(staffList('{"name":"x"}')).toEqual([])
    expect(staffList('null')).toEqual([])
    expect(staffList('42')).toEqual([])
  })

  it('drops entries without a string name', () => {
    expect(staffList('[{"name":"ok"},{"character":"no name"},null,3]')).toEqual([{ name: 'ok' }])
  })
})

describe('DIFF-061 types describe the real wire shapes', () => {
  it('a list item may carry a string', () => {
    const item: MovieListItem = { id: 1, path: '/a.mkv', code: 'A-1', cast: '[]', crew: '[]' }
    expect(typeof item.cast).toBe('string')
    expect(staffList(item.cast)).toEqual([])
  })

  it('a detail row carries arrays', () => {
    const detail: MovieDetail = { id: 1, path: '/a.mkv', code: 'A-1', cast: [{ name: 'x' }], crew: [] }
    expect(Array.isArray(detail.cast)).toBe(true)
  })
})
