/**
 * CCR-001: `locationState()` + `onNavigate()`.
 *
 * These exist because the pre-SDK code reads `location.state` in three places
 * (`App.tsx:98-106` settings background location, `Home.tsx:169-173` return
 * animation, `FolderPage.tsx:46-48` transition direction). Feature packages
 * cannot call `useLocation()` after the F4 split, so the round trip has to be
 * covered here or the transitions silently disappear.
 */
import { describe, expect, it, vi } from 'vitest'
import { createNavigationService } from '../../sdk/context/navigation'
import { createNavigation } from './helpers'

describe('navigation — locationState round trip', () => {
  it('reads back what navigate wrote', () => {
    const { adapter } = createNavigation()
    const nav = createNavigationService(adapter)

    expect(nav.locationState()).toBeNull()
    nav.navigate('/folder', { state: { folderTransition: 'forward' } })
    expect(nav.locationState<{ folderTransition: string }>()).toEqual({ folderTransition: 'forward' })
  })

  it('returns null for an absent or null state', () => {
    const { adapter } = createNavigation()
    const nav = createNavigationService(adapter)
    nav.navigate('/')
    expect(nav.locationState()).toBeNull()
    nav.navigate('/', { state: null })
    expect(nav.locationState()).toBeNull()
  })

  it('keeps falsy but meaningful states (0 / "" / false)', () => {
    const { adapter } = createNavigation()
    const nav = createNavigationService(adapter)
    nav.navigate('/', { state: 0 })
    expect(nav.locationState()).toBe(0)
    nav.navigate('/', { state: false })
    expect(nav.locationState()).toBe(false)
  })

  it('passes `replace` through to the adapter', () => {
    const { adapter, history } = createNavigation()
    const nav = createNavigationService(adapter)
    nav.navigate('/a')
    nav.navigate('/b')
    expect(history.map(h => h.pathname)).toEqual(['/', '/a', '/b'])
    nav.navigate('/c', { replace: true })
    expect(history.map(h => h.pathname)).toEqual(['/', '/a', '/c'])
  })
})

describe('navigation — onNavigate', () => {
  it('fires for path, search and state changes', () => {
    const { adapter } = createNavigation()
    const nav = createNavigationService(adapter)
    const seen: Array<{ pathname: string; search: string; state: unknown }> = []
    nav.onNavigate(info => seen.push(info))

    nav.navigate('/folder?path=/media/a', { state: { folderTransition: 'forward' } })
    nav.navigate('/folder?path=/media/a', { state: { homeReturnTransition: 'back' } })

    expect(seen).toHaveLength(2)
    expect(seen[0]).toEqual({
      pathname: '/folder',
      search: '?path=/media/a',
      state: { folderTransition: 'forward' },
    })
    // Second event is a state-only change: this is the case that must not be
    // filtered out, or the drawer / return animation breaks.
    expect(seen[1].state).toEqual({ homeReturnTransition: 'back' })
  })

  it('unsubscribes', () => {
    const { adapter, listenerCount } = createNavigation()
    const nav = createNavigationService(adapter)
    const cb = vi.fn()
    const unsubscribe = nav.onNavigate(cb)

    nav.navigate('/a')
    expect(cb).toHaveBeenCalledOnce()
    expect(listenerCount()).toBe(1)

    unsubscribe()
    expect(listenerCount()).toBe(0)
    nav.navigate('/b')
    expect(cb).toHaveBeenCalledOnce()
  })

  it('is idempotent on double unsubscribe', () => {
    const { adapter, listenerCount } = createNavigation()
    const nav = createNavigationService(adapter)
    const unsubscribe = nav.onNavigate(() => {})
    unsubscribe()
    expect(() => unsubscribe()).not.toThrow()
    expect(listenerCount()).toBe(0)
  })

  it('stops delivering if the callback unsubscribes itself', () => {
    const { adapter } = createNavigation()
    const nav = createNavigationService(adapter)
    const cb = vi.fn()
    const unsubscribe = nav.onNavigate(info => {
      cb(info)
      unsubscribe()
    })
    nav.navigate('/a')
    nav.navigate('/b')
    expect(cb).toHaveBeenCalledOnce()
  })
})
