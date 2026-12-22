import { useState, useEffect } from 'react'

type ToastItem = { id: number; message: string }

type ToastListener = (message: string) => void
const listeners = new Set<ToastListener>()
const TOAST_MS = 3000
let nextId = 0

export function showToast(message: string) {
  listeners.forEach(fn => fn(message))
}

export function useToastController() {
  const [toasts, setToasts] = useState<ToastItem[]>([])

  useEffect(() => {
    const timers = new Set<number>()
    const add = (message: string) => {
      const id = ++nextId
      setToasts(prev => [...prev, { id, message }])
      const timer = window.setTimeout(() => {
        timers.delete(timer)
        setToasts(prev => prev.filter(t => t.id !== id))
      }, TOAST_MS)
      timers.add(timer)
    }
    listeners.add(add)
    return () => {
      listeners.delete(add)
      timers.forEach(timer => window.clearTimeout(timer))
    }
  }, [])

  return toasts
}
