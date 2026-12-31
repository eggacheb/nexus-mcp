import React from "react";
import { PINNED_STORAGE_KEY, TITLES_STORAGE_KEY } from "../features/workspace/workspaceTypes";

interface AppErrorBoundaryProps {
  children: React.ReactNode;
}

interface AppErrorBoundaryState {
  error: Error | null;
  componentStack: string;
}

const UI_VIEW_CACHE_KEYS = [
  PINNED_STORAGE_KEY,
  TITLES_STORAGE_KEY,
  "nexus-theme",
];

function clearUiViewCacheOnly(): void {
  try {
    for (const key of UI_VIEW_CACHE_KEYS) {
      window.localStorage.removeItem(key);
    }
  } catch {
    // ignore storage restriction
  }
  try {
    window.sessionStorage.clear();
  } catch {
    // ignore storage restriction
  }
  try {
    if (window.location.pathname !== "/") {
      window.history.replaceState(null, "", "/");
    }
  } catch {
    // ignore history error
  }
}

export class AppErrorBoundary extends React.Component<
  AppErrorBoundaryProps,
  AppErrorBoundaryState
> {
  state: AppErrorBoundaryState = {
    error: null,
    componentStack: "",
  };

  static getDerivedStateFromError(error: Error): Partial<AppErrorBoundaryState> {
    return { error };
  }

  componentDidCatch(error: Error, info: React.ErrorInfo): void {
    this.setState({
      error,
      componentStack: info.componentStack ?? "",
    });
  }

  private handleResetAndReload = (): void => {
    clearUiViewCacheOnly();
    window.location.reload();
  };

  private handleDirectReload = (): void => {
    this.setState({ error: null, componentStack: "" }, () => {
      window.location.reload();
    });
  };

  render(): React.ReactNode {
    const { error, componentStack } = this.state;
    if (!error) return this.props.children;

    const detail = [error.message || String(error), componentStack.trim()]
      .filter(Boolean)
      .join("\n");

    return (
      <div
        role="alert"
        style={{
          minHeight: "100vh",
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          padding: "24px",
          background: "var(--nx-bg, #ffffff)",
          color: "var(--nx-text, #17151a)",
          fontFamily:
            'var(--font-sans, "Inter Variable", "Inter", -apple-system, BlinkMacSystemFont, sans-serif)',
        }}
      >
        <div
          style={{
            width: "100%",
            maxWidth: "540px",
            background: "var(--nx-surface, #f8f8f8)",
            border: "none",
            borderRadius: "22px",
            padding: "24px",
            boxShadow: "none",
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: "10px", marginBottom: "8px" }}>
            <span
              aria-hidden="true"
              style={{
                width: "8px",
                height: "8px",
                borderRadius: "999px",
                background: "var(--nx-danger, #dc2626)",
                flexShrink: 0,
              }}
            />
            <h2 style={{ margin: 0, fontSize: "16px", fontWeight: 500, letterSpacing: "-0.015em" }}>
              界面视图状态异常，已拦截白屏
            </h2>
          </div>

          <p
            style={{
              margin: "0 0 14px",
              fontSize: "13px",
              lineHeight: 1.6,
              color: "var(--nx-text2, rgba(23, 21, 26, 0.62))",
            }}
          >
            可能因热更新过渡期旧版浏览器缓存或本地视图状态（localStorage）不兼容触发渲染异常。点击下方按钮将仅重置前端界面视图缓存并刷新，不会清除任何认证凭据、项目配置或 SQLite 历史数据。
          </p>

          <pre
            style={{
              margin: "0 0 16px",
              padding: "12px 14px",
              maxHeight: "180px",
              overflow: "auto",
              fontSize: "12px",
              lineHeight: 1.5,
              borderRadius: "14px",
              background: "var(--nx-surface-elevated, #ffffff)",
              border: "none",
              whiteSpace: "pre-wrap",
              wordBreak: "break-word",
            }}
          >
            {detail}
          </pre>

          <div style={{ display: "flex", gap: "10px", flexWrap: "wrap" }}>
            <button
              type="button"
              onClick={this.handleResetAndReload}
              style={{
                padding: "8px 16px",
                fontSize: "13px",
                fontWeight: 500,
                color: "var(--nx-inverse, #ffffff)",
                background: "var(--nx-primary-fill, #17151a)",
                border: "none",
                borderRadius: "999px",
                cursor: "pointer",
              }}
            >
              清理界面缓存并刷新
            </button>
            <button
              type="button"
              onClick={this.handleDirectReload}
              style={{
                padding: "8px 16px",
                fontSize: "13px",
                fontWeight: 500,
                color: "var(--nx-text, #17151a)",
                background: "var(--nx-surface3, #f1f1f3)",
                border: "none",
                borderRadius: "999px",
                cursor: "pointer",
              }}
            >
              直接重新加载
            </button>
          </div>
        </div>
      </div>
    );
  }
}
