/**
 * The theater/cinema mode context, reshaped for the shell.
 *
 * `frontend/features/detail/Detail.tsx` and
 * `frontend/features/player/VideoPlayer.tsx` call `useTheater()` from
 * `shell/theater`, i.e. two feature packages already import a shell module. F3
 * must not change `frontend/features/**` (that is F4's directory) and must not
 * break those imports, so the module keeps its public API and gains a **bridge**
 * form that works without a shared React tree.
 *
 * A bridge is needed because feature roots are independent React roots
 * (`03 §9`): a context created inside the shell tree cannot reach into them.
 * `TheaterProvider` therefore keeps the state in a module-level observable and
 * every root renders a provider over it, so `useTheater()` reads the same value
 * from any root. The module-level singleton is acceptable because this is shell
 * *UI* state with a single writer, not business state (06 §3 red line 4 is about
 * hidden mutable business data).
 */
import { createContext, useContext, useSyncExternalStore, type ReactNode } from 'react'

interface TheaterContextValue {
  theaterMode: boolean
  setTheaterMode: (value: boolean) => void
}

let theaterMode = false
const listeners = new Set<() => void>()

function emit(): void {
  for (const listener of listeners) listener()
}

export function setGlobalTheaterMode(value: boolean): void {
  if (theaterMode === value) return
  theaterMode = value
  emit()
}

export function getGlobalTheaterMode(): boolean {
  return theaterMode
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function getSnapshot(): boolean {
  return theaterMode
}

const TheaterContext = createContext<TheaterContextValue>({
  theaterMode: false,
  setTheaterMode: () => {},
})

/**
 * Provider used by `shell/main.tsx` **and** by every built-in feature root. Both
 * wrap the same observable, so the shell and the feature always agree.
 */
export function TheaterProvider({ children }: { children: ReactNode }) {
  const mode = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
  return (
    <TheaterContext.Provider value={{ theaterMode: mode, setTheaterMode: setGlobalTheaterMode }}>
      {children}
    </TheaterContext.Provider>
  )
}

/** Alias used by `shell/modules/builtinFeature.tsx` for readability. */
export function TheaterBridge({ children }: { children: ReactNode }) {
  return <TheaterProvider>{children}</TheaterProvider>
}

export function useTheater(): TheaterContextValue {
  return useContext(TheaterContext)
}

/** Test hook. */
export function resetTheater(): void {
  theaterMode = false
  listeners.clear()
}
