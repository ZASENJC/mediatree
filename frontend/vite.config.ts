import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

export default defineConfig({
  plugins: [react()],
  worker: {
    format: 'es',
  },
  build: {
    // three 的渲染器本身约 500 kB，只在打开 VR 画面时加载。
    chunkSizeWarningLimit: 520,
  },
  server: {
    proxy: {
      '/api': 'http://localhost:80',
    },
  },
})
