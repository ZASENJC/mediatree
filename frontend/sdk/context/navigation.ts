import type {
  EventBus,
  ModalHandle,
  ModalSpec,
  NavigationAdapter,
  NavigationInfo,
  NavigationService,
  NavigateOptions,
  TaskProgressApi,
  ToastInput,
  UiEvent,
  UiService,
  Unsubscribe,
} from './types'

/**
 * CCR-001 navigation service.
 *
 * Feature packages may not call `useLocation()` — that is shell state. They get
 * `locationState()` (read) and `onNavigate()` (subscribe) instead, which is what
 * keeps the home↔folder transition animations and the settings drawer's
 * "background location" behaviour alive after the F4 split.
 *
 * The adapter is supplied by the shell (F3). `subscribe` is expected to fire for
 * `state`-only changes too, because `navigate(to, { state })` to the same path is
 * exactly how the drawer pattern works.
 */
export function createNavigationService(adapter: NavigationAdapter): NavigationService {
  const locationState = <T = unknown>(): T | null => {
    const info = adapter.current()
    return info.state === undefined || info.state === null ? null : (info.state as T)
  }

  return {
    navigate(to: string, options?: NavigateOptions) {
      adapter.navigate(to, options)
    },
    locationState,
    onNavigate(cb: (info: NavigationInfo) => void): Unsubscribe {
      let active = true
      const unsubscribe = adapter.subscribe(info => {
        if (!active) return
        cb(info)
      })
      return () => {
        active = false
        unsubscribe()
      }
    },
  }
}

/**
 * Events bus (`03-contracts.md` §9). An event may carry `invalidate` tags; the
 * context wires that to the scoped API cache, so `movies:<media_root>` clears
 * exactly the affected list responses.
 */
export function createEventBus(onEmit?: (event: UiEvent) => void): {
  bus: EventBus
  handlers: () => number
} {
  const listeners = new Map<string, Set<(event: UiEvent) => void>>()

  const bus: EventBus = {
    on(type, cb) {
      let set = listeners.get(type)
      if (!set) {
        set = new Set()
        listeners.set(type, set)
      }
      const handler = cb as (event: UiEvent) => void
      set.add(handler)
      return () => {
        const current = listeners.get(type)
        if (!current) return
        current.delete(handler)
        if (current.size === 0) listeners.delete(type)
      }
    },
    emit(event) {
      // Copy: a handler may unsubscribe itself or others during dispatch.
      const set = listeners.get(event.type)
      if (set) {
        for (const handler of [...set]) {
          try {
            handler(event)
          } catch (error) {
            console.error(`[events] handler for "${event.type}" failed`, error)
          }
        }
      }
      onEmit?.(event)
    },
  }

  return {
    bus,
    handlers: () => {
      let total = 0
      for (const set of listeners.values()) total += set.size
      return total
    },
  }
}

export interface UiServiceOptions {
  toast(message: ToastInput): void
  confirm(message: string): Promise<boolean>
  openModal(spec: ModalSpec): ModalHandle
  taskProgress: TaskProgressApi
}

/** Thin pass-through: the shell owns the actual UI singletons (S5 / S6 / S8). */
export function createUiService(options: UiServiceOptions): UiService {
  return {
    toast: options.toast,
    confirm: options.confirm,
    openModal: options.openModal,
    taskProgress: options.taskProgress,
  }
}

/** `window.confirm`-based default so an unbound context still behaves. */
export function createDefaultUiService(): UiService {
  return createUiService({
    toast(message) {
      const text = typeof message === 'string' ? message : message.message
      console.info(`[toast] ${text}`)
    },
    async confirm(message) {
      if (typeof globalThis.confirm === 'function') return globalThis.confirm(message)
      return false
    },
    openModal() {
      let close: () => void = () => {}
      const closed = new Promise<void>(resolve => {
        close = resolve
      })
      return { close, closed }
    },
    taskProgress: {
      show() {},
      hide() {},
      update() {},
    },
  })
}
