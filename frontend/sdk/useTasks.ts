import { useSyncExternalStore } from 'react'
import { subscribeTasks, taskSnapshot, type TaskSnapshot } from './tasks'

export function useTasks(): TaskSnapshot {
  return useSyncExternalStore(subscribeTasks, taskSnapshot, taskSnapshot)
}
