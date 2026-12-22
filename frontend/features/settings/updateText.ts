export const formatPackageSize = (size?: number) => {
  if (!size || size <= 0) return '大小未知'
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`
  return `${(size / 1024 / 1024).toFixed(1)} MB`
}

export const sourceLabel = (source?: string) => {
  if (source === 'app-package') return '应用包'
  if (source === 'docker-image') return 'Docker 镜像'
  return '镜像内置'
}

export const statusLabel = (status?: string) => {
  switch (status) {
    case 'downloading': return '下载中'
    case 'verifying': return '校验中'
    case 'installing': return '安装中'
    case 'restarting': return '重启中'
    case 'error': return '失败'
    case 'success': return '完成'
    default: return '空闲'
  }
}

export const normalizeVersion = (version?: string) => (version || '').replace(/^v/i, '')

export const compareVersions = (a?: string, b?: string) => {
  const left = normalizeVersion(a).split(/[.-]/).map(part => Number.parseInt(part, 10))
  const right = normalizeVersion(b).split(/[.-]/).map(part => Number.parseInt(part, 10))
  const length = Math.max(left.length, right.length)
  for (let i = 0; i < length; i++) {
    const leftPart = Number.isFinite(left[i]) ? left[i] : 0
    const rightPart = Number.isFinite(right[i]) ? right[i] : 0
    if (leftPart !== rightPart) return leftPart > rightPart ? 1 : -1
  }
  return 0
}

export const isDockerSetupError = (message?: string) => {
  const text = message || ''
  return text.includes('Docker CLI') || text.includes('Docker socket') || text.includes('/var/run/docker.sock')
}

export const getDockerUpdateShortError = (message?: string) => {
  if (!isDockerSetupError(message)) return message || '完整镜像更新失败'
  return '当前容器无法直接更新镜像，请在宿主机执行 docker compose pull && docker compose up -d。'
}

export const getDockerUpdateGuide = (message?: string) => {
  const text = (message || '').trim()
  if (!text) return ''
  if (text.includes('Docker CLI')) {
    return '当前镜像缺少 Docker CLI，不能在设置页替换容器。请在宿主机执行 docker compose pull && docker compose up -d。'
  }
  if (text.includes('Docker socket') || text.includes('/var/run/docker.sock')) {
    return '当前容器没有挂载 Docker socket，不能在设置页替换容器。请在宿主机执行 docker compose pull && docker compose up -d。'
  }
  return ''
}
