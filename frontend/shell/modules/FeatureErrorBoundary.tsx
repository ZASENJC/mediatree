/**
 * The shell's error boundary (`03-contracts.md` §9: "应用壳为每个功能包挂载点包
 * 一层错误边界：加载或渲染失败时，只在该区域显示错误和"重试"按钮"）。
 *
 * OBS-6 in `specs/frontend-inventory.md` records that the app has **no** runtime
 * error boundary: `components/ErrorBoundary.tsx` is a dead file without an
 * `onReset`, so any render exception white-screens the whole app. This is a new
 * component on purpose — it takes an `onReset` and therefore can actually
 * re-attempt the mount, which the dead file cannot.
 *
 * Two instances are used per feature: one around the React subtree inside the
 * feature's own root, and one around the imperative mount step (a load or
 * `mount()` failure is not a React render error and never reaches a boundary).
 */
import { Component, type ErrorInfo, type ReactNode } from 'react'
import { FeatureLoadError } from './descriptor'

export interface FeatureErrorBoundaryProps {
  /** Feature id, used in the message and in `console.error` context. */
  featureId: string
  /** Re-attempt mount/render. Called by the 重试 button. */
  onReset?: () => void
  /** Optional label; defaults to the localized "该区域". */
  title?: string
  children?: ReactNode
}

interface FeatureErrorBoundaryState {
  error: Error | null
}

export class FeatureErrorBoundary extends Component<
  FeatureErrorBoundaryProps,
  FeatureErrorBoundaryState
> {
  state: FeatureErrorBoundaryState = { error: null }

  static getDerivedStateFromError(error: Error): FeatureErrorBoundaryState {
    return { error }
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    // Kept as a console line rather than a toast: `04 §6.1` requires the fallback
    // UI not to interrupt the rest of the page, and the same rule applies to a
    // single feature failing to render.
    console.error(`[shell:${this.props.featureId}] render failed`, error, info.componentStack)
  }

  private reset = (): void => {
    this.setState({ error: null })
    this.props.onReset?.()
  }

  render(): ReactNode {
    const { error } = this.state
    if (!error) return this.props.children
    return (
      <FeatureErrorFallback
        featureId={this.props.featureId}
        title={this.props.title}
        error={error}
        onRetry={this.reset}
      />
    )
  }
}

export interface FeatureErrorFallbackProps {
  featureId: string
  title?: string
  error: Error | null
  onRetry: () => void
}

/** The visible part; shared by the boundary and by mount-time failures. */
export function FeatureErrorFallback({ featureId, title, error, onRetry }: FeatureErrorFallbackProps) {
  // 有的浏览器会记住取失败的脚本，只有刷新整页才会重新取。
  const missingScript = error instanceof FeatureLoadError && error.stage === 'builtin'
  return (
    <div
      className="mt-feature-error glass-panel mx-auto my-6 w-full max-w-xl p-6 text-center"
      role="alert"
      data-mt-feature-error={featureId}
    >
      <div className="mx-auto mb-3 flex h-10 w-10 items-center justify-center rounded-2xl bg-apple-yellow/10">
        <svg className="h-5 w-5 text-apple-yellow" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
          <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 9v2m0 4h.01M10.29 3.86L1.82 18a2 2 0 001.71 3h16.94a2 2 0 001.71-3L13.71 3.86a2 2 0 00-3.42 0z" />
        </svg>
      </div>
      <h2 className="text-base font-semibold text-white">{title || '这个区域加载失败'}</h2>
      <p className="mt-1 text-xs text-gray-400">
        {missingScript
          ? '页面没有加载出来，可能是网络不稳定，或者服务刚重启。'
          : error?.message || '功能包未能加载，页面其它部分仍可正常使用。'}
      </p>
      <button
        type="button"
        onClick={missingScript ? () => window.location.reload() : onRetry}
        className="glass-button-primary mt-4 px-4 py-2 text-sm"
      >
        {missingScript ? '重新加载' : '重试'}
      </button>
    </div>
  )
}
