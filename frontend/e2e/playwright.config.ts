import { defineConfig } from '@playwright/test'

const baseURL = process.env.E2E_BASE_URL
if (!baseURL) {
  throw new Error('没有设置 E2E_BASE_URL。先启动测试后端，再写明地址运行，例如 E2E_BASE_URL=http://127.0.0.1:39100 npm run e2e')
}

export default defineConfig({
  testDir: '.',
  outputDir: 'test-results',
  // 所有用例共用一个后端，写操作会互相影响，只能逐个跑。
  workers: 1,
  // 本机常有别的任务在跑，等待时间留得宽一些。
  timeout: 150_000,
  expect: { timeout: 20_000 },
  reporter: 'list',
  use: {
    baseURL,
    locale: 'zh-CN',
    screenshot: 'only-on-failure',
    trace: 'retain-on-failure',
    launchOptions: {
      executablePath: process.env.E2E_CHROMIUM ?? '/usr/bin/chromium',
      // 刮削结果里的封面是外部网址，测试不访问外网。
      // 没有显卡的机器用软件渲染，否则 VR 画面没有 WebGL 可用。
      args: ['--no-sandbox', '--autoplay-policy=no-user-gesture-required', '--use-angle=swiftshader', '--enable-unsafe-swiftshader', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1'],
    },
  },
  projects: [
    { name: 'setup', testMatch: 'first-run.setup.ts' },
    {
      name: 'app',
      testMatch: '*.spec.ts',
      dependencies: ['setup'],
      use: { storageState: 'e2e/test-results/session.json', viewport: { width: 1280, height: 800 } },
    },
  ],
})
