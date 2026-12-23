import { useCallback, useEffect, useRef, useState } from 'react'
import { api, type Movie } from '../sdk/api'
import { errorText, isAbortError } from '../sdk/api/errors'

const DEBOUNCE_MS = 300

interface SearchResult {
  movies: Movie[]
  total: number
  loading: boolean
  error: string
}

const EMPTY: SearchResult = { movies: [], total: 0, loading: false, error: '' }

/**
 * 顶栏搜索。新的一次搜索会取消上一次，慢响应不会盖掉新结果；
 * 输入法组词期间不搜索，否则拼音打到一半的字母也会发出去。
 */
export function useLibrarySearch(onSearch: () => void) {
  const [query, setQuery] = useState('')
  const [composing, setComposing] = useState(false)
  const [result, setResult] = useState<SearchResult>(EMPTY)
  const requestRef = useRef<AbortController | null>(null)
  const onSearchRef = useRef(onSearch)
  onSearchRef.current = onSearch

  const cancel = useCallback(() => {
    requestRef.current?.abort()
    requestRef.current = null
  }, [])

  const search = useCallback(async (text: string) => {
    cancel()
    const request = new AbortController()
    requestRef.current = request
    setResult(current => ({ ...current, loading: true, error: '' }))
    onSearchRef.current()
    try {
      const data = await api.search(text, undefined, request.signal)
      if (request.signal.aborted) return
      setResult({ movies: data.movies, total: data.total, loading: false, error: '' })
    } catch (error) {
      if (request.signal.aborted || isAbortError(error)) return
      setResult({ ...EMPTY, error: errorText(error, '搜索失败，请稍后再试') })
    }
  }, [cancel])

  useEffect(() => {
    if (composing) return
    const text = query.trim()
    if (!text) {
      cancel()
      setResult(EMPTY)
      return
    }
    const timer = window.setTimeout(() => void search(text), DEBOUNCE_MS)
    return () => window.clearTimeout(timer)
  }, [query, composing, search, cancel])

  useEffect(() => cancel, [cancel])

  const clear = useCallback(() => setQuery(''), [])

  const submit = useCallback(() => {
    const text = query.trim()
    if (text) void search(text)
  }, [query, search])

  return {
    query,
    result,
    submit,
    clear,
    /** 直接展开到搜索框上。 */
    inputProps: {
      value: query,
      onChange: (event: React.ChangeEvent<HTMLInputElement>) => setQuery(event.target.value),
      onCompositionStart: () => setComposing(true),
      onCompositionEnd: () => setComposing(false),
    },
  }
}
