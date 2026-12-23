// @vitest-environment jsdom
/**
 * Catalogue, route matching, safe point and the playback monitor.
 *
 * These four together are what makes "hot swap only at a safe point" (§6.2)
 * testable: the catalogue decides *which* version applies, the matcher decides
 * *when*, the gate decides *whether*, and the monitor decides whether playback is
 * holding the lock.
 */
import { afterEach, describe, expect, it, vi } from 'vitest'
import { FeatureCatalog, compilePattern, matchPattern } from '../../shell/modules/catalog'
import { PlaybackLock } from '../../shell/modules/runtime'
import { SafePointGate } from '../../shell/modules/safePoint'
import { createPlaybackMonitor, SUBTITLE_FONT_URL } from '../../shell/modules/playbackMonitor'
import type { FeatureDescriptor } from '../../shell/modules/descriptor'
import { builtinDescriptors } from '../../shell/modules/builtinBundle'

const descriptor = (id: string, overrides: Partial<FeatureDescriptor> = {}): FeatureDescriptor => ({
  id,
  version: '1.0.00',
  kind: 'frontend-feature',
  source: 'builtin',
  entry: `builtin:${id}`,
  css: [],
  routes: ['/'],
  requires_api: [],
  ...overrides,
})

describe('route matching', () => {
  it('matches literal routes exactly', () => {
    const matcher = compilePattern('/browse')
    expect(matchPattern('/browse', matcher)).toEqual({})
    expect(matchPattern('/browse/', matcher)).toEqual({})
    expect(matchPattern('/browse/extra', matcher)).toBeNull()
    expect(matchPattern('/', matcher)).toBeNull()
  })

  it('captures route params', () => {
    const matcher = compilePattern('/detail/:id')
    expect(matchPattern('/detail/42', matcher)).toEqual({ id: '42' })
    expect(matchPattern('/detail/42/extra', matcher)).toBeNull()
  })

  it('decodes params', () => {
    const matcher = compilePattern('/detail/:id')
    expect(matchPattern('/detail/a%20b', matcher)).toEqual({ id: 'a b' })
  })

  it('supports the * catch-all the login screen needs', () => {
    const matcher = compilePattern('*')
    expect(matchPattern('/anything/at/all', matcher)).toEqual({})
    expect(matchPattern('/', matcher)).toEqual({})
  })

  it('prefers the more specific route', () => {
    const catalog = new FeatureCatalog({
      builtin: [
        descriptor('home', { routes: ['/'] }),
        descriptor('browse', { routes: ['/browse'] }),
        descriptor('detail', { routes: ['/detail/:id'] }),
      ],
    })
    expect(catalog.match('/')?.featureId).toBe('home')
    expect(catalog.match('/browse')?.featureId).toBe('browse')
    expect(catalog.match('/detail/7')?.featureId).toBe('detail')
    expect(catalog.match('/detail/7')?.params).toEqual({ id: '7' })
    expect(catalog.match('/nope')).toBeNull()
  })

  it('knows every built-in route', () => {
    const catalog = new FeatureCatalog({ builtin: builtinDescriptors() })
    const patterns = catalog.routePatterns()
    for (const expected of ['/', '/browse', '/folder', '/detail/:id', '/favorites', '/settings', '/library-health', '/login', '/setup']) {
      expect(patterns).toContain(expected)
    }
  })
})

describe('catalogue — remote vs built-in', () => {
  it('starts on the built-in bundle', () => {
    const catalog = new FeatureCatalog({ builtin: [descriptor('home')] })
    expect(catalog.isRemoteActive()).toBe(false)
    expect(catalog.get('home')?.source).toBe('builtin')
  })

  it('applies a remote manifest for the ids it lists and keeps the rest built-in', () => {
    const catalog = new FeatureCatalog({ builtin: [descriptor('home'), descriptor('browse')] })
    catalog.applyRemote(
      [descriptor('home', { version: '2.0.00', source: 'remote', entry: '/modules/home/2.0.00/index.js' })],
      '2.0.00',
    )

    expect(catalog.isRemoteActive()).toBe(true)
    expect(catalog.get('home')?.version).toBe('2.0.00')
    expect(catalog.get('home')?.source).toBe('remote')
    // A partial manifest must not blank out a page the shell still ships.
    expect(catalog.get('browse')?.source).toBe('builtin')
    expect(catalog.getManifestVersion()).toBe('2.0.00')
  })

  it('falls back to the built-in descriptor for one broken feature', () => {
    const catalog = new FeatureCatalog({ builtin: [descriptor('home')] })
    catalog.applyRemote(
      [descriptor('home', { version: '2.0.00', source: 'remote', entry: '/modules/home/2.0.00/index.js' })],
      '2.0.00',
    )
    expect(catalog.get('home')?.source).toBe('remote')

    const builtin = catalog.fallBackToBuiltin('home', descriptor('home'))
    expect(builtin?.source).toBe('builtin')
    expect(catalog.get('home')?.version).toBe('1.0.00')
  })
})

describe('catalogue — playback pin (§6.2)', () => {
  it('refuses a new version while the lock holds the feature', () => {
    const lock = new PlaybackLock()
    const catalog = new FeatureCatalog({ builtin: [descriptor('player')], playbackLock: lock })

    expect(catalog.nextVersion('player', descriptor('player', { version: '2.0.00' }))).not.toBeNull()

    lock.acquire(SUBTITLE_FONT_URL)
    expect(catalog.nextVersion('player', descriptor('player', { version: '2.0.00' }))).toBeNull()
    // Other features are unaffected: only playback is pinned.
    expect(catalog.nextVersion('home', descriptor('home', { version: '2.0.00' }))).not.toBeNull()

    lock.release()
    expect(catalog.nextVersion('player', descriptor('player', { version: '2.0.00' }))).not.toBeNull()
  })

  it('pins explicitly, independently of the lock object', () => {
    const catalog = new FeatureCatalog({ builtin: [descriptor('extension-ass')] })
    catalog.pin(['extension-ass'])
    expect(catalog.isPinned('extension-ass')).toBe(true)
    expect(catalog.nextVersion('extension-ass', descriptor('extension-ass', { version: '2.0.00' }))).toBeNull()
    catalog.unpin()
    expect(catalog.nextVersion('extension-ass', descriptor('extension-ass', { version: '2.0.00' }))).not.toBeNull()
  })

  it('returns null for an unchanged version (no pointless swap)', () => {
    const catalog = new FeatureCatalog({ builtin: [descriptor('home')] })
    expect(catalog.nextVersion('home', descriptor('home'))).toBeNull()
  })
})

describe('safe point (§6.2)', () => {
  it('is safe with nothing busy', () => {
    const gate = new SafePointGate({ now: () => 1000 })
    expect(gate.isSafe()).toBe(true)
    expect(gate.snapshot().safe).toBe(true)
  })

  it('is unsafe while a modal, a dirty form or a video is open', () => {
    const gate = new SafePointGate()
    const releaseModal = gate.hold('modal')
    expect(gate.isSafe()).toBe(false)
    expect(gate.snapshot().busy.modal).toBe(1)
    releaseModal()
    expect(gate.isSafe()).toBe(true)

    const releaseForm = gate.hold('form')
    expect(gate.snapshot().busy.form).toBe(1)
    releaseForm()

    gate.markBusy('video')
    expect(gate.isSafe()).toBe(false)
    gate.markIdle('video')
    expect(gate.isSafe()).toBe(true)
  })

  it('is refcounted so one release does not clear a second holder', () => {
    const gate = new SafePointGate()
    gate.markBusy('modal')
    gate.markBusy('modal')
    gate.markIdle('modal')
    expect(gate.snapshot().busy.modal).toBe(1)
    gate.markIdle('modal')
    expect(gate.snapshot().busy.modal).toBe(0)
  })

  it('honours settleMs so a burst of navigations triggers one swap', () => {
    let now = 0
    const gate = new SafePointGate({ now: () => now, settleMs: 50 })
    gate.setRoute('/browse')
    expect(gate.isSafe()).toBe(false)
    now = 49
    expect(gate.isSafe()).toBe(false)
    now = 50
    expect(gate.isSafe()).toBe(true)
  })

  it('notifies subscribers on bus/route changes', () => {
    const gate = new SafePointGate()
    const seen: boolean[] = []
    const unsubscribe = gate.onChange(snapshot => seen.push(snapshot.safe))
    gate.markBusy('modal')
    gate.markIdle('modal')
    unsubscribe()
    gate.markBusy('video')
    expect(seen).toEqual([false, true])
  })

  it('resolves whenSafe once the gate opens', async () => {
    const gate = new SafePointGate()
    gate.markBusy('modal')
    const pending = gate.whenSafe()
    let resolved = false
    void pending.then(() => {
      resolved = true
    })
    await Promise.resolve()
    expect(resolved).toBe(false)

    gate.markIdle('modal')
    await pending
    expect(resolved).toBe(true)
  })

  it('resolves whenSafe when the signal aborts', async () => {
    const gate = new SafePointGate()
    gate.markBusy('modal')
    const controller = new AbortController()
    const pending = gate.whenSafe(controller.signal)
    controller.abort()
    await pending
  })
})

describe('playback monitor — what the playback lock pins (§6.2)', () => {
  afterEach(() => {
    document.body.innerHTML = ''
  })

  function video(): HTMLVideoElement {
    const element = document.createElement('video')
    document.body.appendChild(element)
    return element
  }

  it('locks when a <video> starts playing, wherever its React root is', () => {
    const lock = new PlaybackLock()
    const gate = new SafePointGate()
    const monitor = createPlaybackMonitor({ playbackLock: lock, safePoint: gate })

    expect(lock.active).toBe(false)
    const element = video()

    element.dispatchEvent(new Event('play'))
    expect(lock.active).toBe(true)
    expect(lock.locks('player')).toBe(true)
    expect(lock.locks('extension-ass')).toBe(true)
    expect(lock.locks('extension-vr')).toBe(true)
    expect(lock.subtitleFontUrl).toBe(SUBTITLE_FONT_URL)
    // The same event feeds the safe point, so both stay consistent.
    expect(gate.isSafe()).toBe(false)

    element.dispatchEvent(new Event('pause'))
    expect(lock.active).toBe(false)
    expect(gate.isSafe()).toBe(true)

    monitor.stop()
  })

  it('treats "ended" as a stop and "playing" as a start', () => {
    const lock = new PlaybackLock()
    const monitor = createPlaybackMonitor({ playbackLock: lock })
    const element = video()

    element.dispatchEvent(new Event('playing'))
    expect(lock.active).toBe(true)
    element.dispatchEvent(new Event('ended'))
    expect(lock.active).toBe(false)

    monitor.stop()
  })

  it('离开页面时视频先被移出文档，锁也要放开', () => {
    const lock = new PlaybackLock()
    const monitor = createPlaybackMonitor({ playbackLock: lock })
    const element = video()

    element.dispatchEvent(new Event('playing'))
    element.remove()
    element.dispatchEvent(new Event('pause'))
    expect(lock.active).toBe(false)

    monitor.stop()
  })

  it('stays locked while one of two videos is still playing', () => {
    const lock = new PlaybackLock()
    const monitor = createPlaybackMonitor({ playbackLock: lock })
    const first = video()
    const second = video()

    first.dispatchEvent(new Event('play'))
    second.dispatchEvent(new Event('play'))
    expect(lock.holdersCount).toBe(1)

    first.dispatchEvent(new Event('pause'))
    expect(lock.active).toBe(true)

    second.dispatchEvent(new Event('pause'))
    expect(lock.active).toBe(false)

    monitor.stop()
  })

  it('ignores events from non-video targets', () => {
    const lock = new PlaybackLock()
    const monitor = createPlaybackMonitor({ playbackLock: lock })
    const div = document.createElement('div')
    document.body.appendChild(div)
    div.dispatchEvent(new Event('play'))
    expect(lock.active).toBe(false)
    monitor.stop()
  })

  it('supports a manual hold for a page that knows it is a playback page', () => {
    const lock = new PlaybackLock()
    const monitor = createPlaybackMonitor({ playbackLock: lock })
    const release = monitor.hold()
    expect(lock.active).toBe(true)
    expect(monitor.playing()).toBe(true)
    release()
    expect(lock.active).toBe(false)
    monitor.stop()
  })

  it('removes its listeners on stop', () => {
    const lock = new PlaybackLock()
    const monitor = createPlaybackMonitor({ playbackLock: lock })
    monitor.stop()

    video().dispatchEvent(new Event('play'))
    expect(lock.active).toBe(false)
  })
})

describe('PlaybackMonitor + catalogue: a locked feature is never swapped', () => {
  it('keeps the player version while a video plays, then releases', async () => {
    const lock = new PlaybackLock()
    const catalog = new FeatureCatalog({
      builtin: [descriptor('player'), descriptor('home')],
      playbackLock: lock,
    })
    const monitor = createPlaybackMonitor({ playbackLock: lock })
    const element = document.createElement('video')
    document.body.appendChild(element)

    element.dispatchEvent(new Event('play'))

    const pending: string[] = []
    lock.defer('player', () => {
      pending.push('player')
    })
    expect(pending).toEqual([])

    element.dispatchEvent(new Event('pause'))
    await Promise.resolve()
    expect(pending).toEqual(['player'])
    expect(catalog.nextVersion('player', descriptor('player', { version: '2.0.00' }))).not.toBeNull()

    monitor.stop()
    document.body.innerHTML = ''
  })
})

describe('safe point + monitor integration', () => {
  it('markBusy from the monitor and isSafe agree', () => {
    const lock = new PlaybackLock()
    const gate = new SafePointGate()
    const monitor = createPlaybackMonitor({ playbackLock: lock, safePoint: gate })
    const element = document.createElement('video')
    document.body.appendChild(element)

    element.dispatchEvent(new Event('play'))
    expect(gate.snapshot().busy.video).toBe(1)

    element.dispatchEvent(new Event('pause'))
    expect(gate.snapshot().busy.video).toBe(0)

    monitor.stop()
    document.body.innerHTML = ''
  })
})

describe('safe point subscribers are cleaned up', () => {
  it('does not call a removed subscriber', () => {
    const gate = new SafePointGate()
    const spy = vi.fn()
    const unsubscribe = gate.onChange(spy)
    unsubscribe()
    gate.markBusy('modal')
    expect(spy).not.toHaveBeenCalled()
  })
})
