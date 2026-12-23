/**
 * The shell's feature mount point — the one place that turns a descriptor into a
 * live feature root.
 *
 * Responsibilities (`03-contracts.md` §9, `04-hot-swap.md` §6.2):
 * - own the `<div>` a feature mounts into, and re-create it on **explicit** retry (a
 *   React root that failed to mount cannot be reused);
 * - show a failure **only in this region**, with a 重试 button (OBS-6), and never
 *   loop: a failed mount is terminal until the user asks for a retry or the route
 *   changes;
 * - push new props with `update()` when the route changed but the feature did not,
 *   so a param-only navigation (`/detail/1` → `/detail/2`) does not remount;
 * - unmount when the region goes away, so `ctx.lifetime.stats()` returns to the
 *   pre-mount values (`04 §6.3`);
 * - only swap at a **safe point** and never while the **playback lock** holds the
 *   feature (§6.2). A swap that cannot run yet is remembered and applied when the
 *   gate next reports safe.
 *
 * The DOM contract is `data-mt-feature-root="<id>"` plus `data-mt-feature-version`,
 * which the runtime and the E2E evidence script assert on.
 */

import { useCallback, useEffect, useRef, useState } from 'react'
import type { FeatureDescriptor } from './descriptor'
import type { MountProps } from '../../sdk/context/types'
import type { FeatureRuntime, FeatureRuntimeState, PlaybackLock } from './runtime'
import type { SafePointGate } from './safePoint'
import { FeatureErrorBoundary, FeatureErrorFallback } from './FeatureErrorBoundary'

export interface FeatureMountPointProps {
  featureId: string
  descriptor: FeatureDescriptor | null
  runtime: FeatureRuntime
  playbackLock?: PlaybackLock
  safePoint?: SafePointGate
  props: MountProps
  /** `true` while this region owns the current route. */
  active: boolean
}

export function FeatureMountPoint({
  featureId,
  descriptor,
  runtime,
  playbackLock,
  safePoint,
  props,
  active,
}: FeatureMountPointProps) {
  const hostRef = useRef<HTMLDivElement | null>(null)
  const [state, setState] = useState<FeatureRuntimeState>(() => runtime.state(featureId))
  const [localError, setLocalError] = useState<Error | null>(null)
  const [hostKey, setHostKey] = useState(0)
  const [attempt, setAttempt] = useState(0)
  const propsRef = useRef(props)
  propsRef.current = props
  const descriptorRef = useRef(descriptor)
  descriptorRef.current = descriptor
  const pendingRef = useRef<FeatureDescriptor | null>(null)

  useEffect(() => runtime.subscribeState(featureId, setState), [runtime, featureId])

  /** `true` when a swap may run right now (§6.2 safe point + playback lock). */
  const canSwap = useCallback(() => {
    if (playbackLock?.locks(featureId)) return false
    if (safePoint && !safePoint.isSafe()) return false
    return true
  }, [playbackLock, safePoint, featureId])

  const runMount = useCallback(
    async (target: FeatureDescriptor | null) => {
      const host = hostRef.current
      if (!host || !target) return
      try {
        if (!runtime.isMountedIn(featureId, host)) {
          const mountedWith = propsRef.current
          await runtime.mount(target, host, { props: mountedWith })
          setLocalError(null)
          // The route may have changed (`/detail/1` → `/detail/2`) while the chunk loaded.
          if (propsRef.current !== mountedWith) void runtime.update(featureId, propsRef.current)
          return
        }
        if (!canSwap()) {
          pendingRef.current = target
          return
        }
        pendingRef.current = null
        const result = await runtime.swap(featureId, target, host, { props: propsRef.current })
        if (result.reloaded) {
          console.warn(
            `[shell:${featureId}] new version failed to load (${result.error?.message}); ` +
              're-mounted the previous version with its snapshot',
          )
        }
      } catch (error) {
        // Terminal until the user retries: a failed mount must not auto-loop.
        setLocalError(error instanceof Error ? error : new Error(String(error)))
      }
    },
    [runtime, featureId, canSwap],
  )

  // First mount, descriptor change, and explicit retry.
  useEffect(() => {
    if (!active) return
    void runMount(descriptor)
    // `attempt` is the retry trigger; `hostKey` supplies the fresh host element.
  }, [active, descriptor, hostKey, attempt, runMount])

  // Leaving the route removes this component without `active` ever turning false; without
  // this the page keeps running (video, timers, portals) and comes back blank.
  useEffect(() => {
    const host = hostRef.current
    return () => {
      if (host) void runtime.unmountFrom(featureId, host)
    }
  }, [runtime, featureId, hostKey])

  // A deferred swap runs as soon as the safe point opens (§6.2 "离开播放页后再切换").
  useEffect(() => {
    if (!safePoint) return
    return safePoint.onChange(() => {
      const pending = pendingRef.current
      if (!pending || !canSwap()) return
      pendingRef.current = null
      void runMount(pending)
    })
  }, [safePoint, canSwap, runMount])

  // Prop updates reuse the same root; only a descriptor change remounts.
  useEffect(() => {
    if (!active || !runtime.isMounted(featureId)) return
    void runtime.update(featureId, props)
  }, [runtime, featureId, active, props])

  useEffect(() => {
    if (active) return
    pendingRef.current = null
    setLocalError(null)
    void runtime.unmount(featureId)
  }, [active, runtime, featureId])

  const retry = useCallback(() => {
    setLocalError(null)
    // A fresh host element: React cannot re-create a root on a container whose
    // previous root already threw during mount.
    setHostKey(key => key + 1)
    setAttempt(value => value + 1)
  }, [])

  const error = localError ?? (runtime.isMounted(featureId) ? null : state.error)

  return (
    <div
      className="mt-feature-region"
      data-mt-feature-region={featureId}
      data-mt-feature-version={descriptor?.version ?? ''}
    >
      <div key={hostKey} ref={hostRef} className="mt-feature-root" data-mt-feature-root={featureId} />
      {error && (
        // Both layers matter: the boundary catches render-time throws inside the
        // feature root, while the fallback below catches load/mount rejects, which
        // never reach React at all.
        <FeatureErrorBoundary featureId={featureId} onReset={retry}>
          <FeatureErrorFallback featureId={featureId} error={error} onRetry={retry} />
        </FeatureErrorBoundary>
      )}
    </div>
  )
}
