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
          background: "var(--vgo-bg, #f6f7fb)",
          color: "var(--vgo-text, #1c2030)",
          fontFamily:
            'var(--vgo-font-sans, -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif)',
        }}
      >
        <div
          style={{
            width: "100%",
            maxWidth: "540px",
            background: "var(--vgo-surface, #ffffff)",
            border: "1px solid var(--vgo-border, rgba(28, 32, 48, 0.12))",
            borderRadius: "14px",
            padding: "24px",
            boxShadow: "0 10px 30px rgba(15, 23, 42, 0.08)",
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: "10px", marginBottom: "8px" }}>
            <span
              aria-hidden="true"
              style={{
                width: "10px",
                height: "10px",
                borderRadius: "999px",
                background: "#d9534f",
                flexShrink: 0,
              }}
            />
            <h2 style={{ margin: 0, fontSize: "16px", fontWeight: 600 }}>
              界面视图状态异常，已拦截白屏
            </h2>
          </div>

          <p
            style={{
              margin: "0 0 14px",
              fontSize: "13px",
              lineHeight: 1.6,
              color: "var(--vgo-text-muted, #5d6478)",
            }}
          >
            可能因热更新过渡期旧版浏览器缓存或本地视图状态（localStorage）不兼容触发渲染异常。点击下方按钮将仅重置前端界面视图缓存并刷新，不会清除任何认证凭据、项目配置或 SQLite 历史数据。
          </p>

          <pre
            style={{
              margin: "0 0 16px",
              padding: "10px 12px",
              maxHeight: "180px",
              overflow: "auto",
              fontSize: "12px",
              lineHeight: 1.5,
              borderRadius: "8px",
              background: "var(--vgo-bg-subtle, rgba(15, 23, 42, 0.04))",
              border: "1px solid var(--vgo-border, rgba(28, 32, 48, 0.08))",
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
                padding: "8px 14px",
                fontSize: "13px",
                fontWeight: 600,
                color: "#ffffff",
                background: "var(--vgo-brand, #5165c2)",
                border: "none",
                borderRadius: "8px",
                cursor: "pointer",
              }}
            >
              清理界面缓存并刷新
            </button>
            <button
              type="button"
              onClick={this.handleDirectReload}
              style={{
                padding: "8px 14px",
                fontSize: "13px",
                fontWeight: 500,
                color: "var(--vgo-text, #1c2030)",
                background: "transparent",
                border: "1px solid var(--vgo-border, rgba(28, 32, 48, 0.16))",
                borderRadius: "8px",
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
