import type { HomeRuntime } from './runtime'

/** 右键点中的文件夹，菜单和各个窗口都对它操作。 */
export interface ActiveFolder {
  path: string
  mediaRoot: string
  name: string
  specialCount: number
  showSpecials: boolean
}

export interface FolderActionProps {
  runtime: HomeRuntime
  folder: ActiveFolder
  load: () => Promise<void>
}
