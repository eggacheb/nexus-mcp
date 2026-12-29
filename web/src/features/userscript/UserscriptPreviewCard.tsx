export type UserscriptPreviewTab = "widget" | "permission";
export type UserscriptBrowserKind = "chrome" | "edge";

export function UserscriptPreviewCard({
  effectiveMention,
  previewTab,
  onPreviewTabChange,
  browser,
}: {
  effectiveMention: string;
  previewTab: UserscriptPreviewTab;
  onPreviewTabChange: (next: UserscriptPreviewTab) => void;
  browser: UserscriptBrowserKind;
}) {
  const browserLabel = browser === "edge" ? "Edge" : "Chrome 138+";
  const plainConnector = effectiveMention.replace(/^@/, "");

  return (
    <div className="us-preview">
      <div className="us-preview__head">
        <span className="us-eyebrow us-eyebrow--flush">实时示意</span>
        <div className="us-seg" role="tablist" aria-label="切换示意视图">
          <button
            type="button"
            role="tab"
            aria-selected={previewTab === "widget"}
            className={previewTab === "widget" ? "is-on" : ""}
            onClick={() => onPreviewTabChange("widget")}
          >
            生效效果
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={previewTab === "permission"}
            className={previewTab === "permission" ? "is-on" : ""}
            onClick={() => onPreviewTabChange("permission")}
          >
            权限开关
          </button>
        </div>
      </div>

      <div
        className="us-island us-preview__stage"
        aria-label={
          previewTab === "widget"
            ? "Gemini 自动注入效果图"
            : "油猴扩展权限开关位置示意图"
        }
      >
        {previewTab === "widget" ? (
          <div className="us-scene-effect">
            <div className="us-bubble-user">
              <span className="us-bubble-mention">{effectiveMention}</span>
              <span>帮我看下当前项目目录结构</span>
            </div>

            <div className="us-bubble-ai">
              <div className="us-bubble-route">
                <i className="us-bubble-dot" aria-hidden="true" />
                <span>已路由至 {plainConnector} · list_dir</span>
              </div>
              <div className="us-skeleton-lines" aria-hidden="true">
                <span style={{ width: "84%" }} />
                <span style={{ width: "58%" }} />
              </div>
            </div>

            <div className="us-composer-mock">
              <div className="us-composer-mock__text">
                <span className="us-bubble-mention">{effectiveMention}</span>
                <span className="us-composer-mock__ph">发消息自动前置…</span>
              </div>
              <span className="us-composer-mock__send" aria-hidden="true">
                ↑
              </span>
            </div>
          </div>
        ) : (
          <div className="us-scene-perm">
            <div className="us-perm-head">
              <div>
                <div className="us-perm-title">Tampermonkey</div>
                <div className="us-perm-sub">{browserLabel} 扩展详情页</div>
              </div>
              <span className="us-mock-sw is-on" aria-hidden="true">
                <i />
              </span>
            </div>

            <div className="us-perm-list">
              <div className="us-perm-item">
                <div className="us-perm-item__top">
                  <span className="us-perm-item__name">
                    <span>允许运行用户脚本</span>
                    <span className="us-perm-tag">必开</span>
                  </span>
                  <span className="us-mock-sw is-on" aria-hidden="true">
                    <i />
                  </span>
                </div>
                <p className="us-perm-item__desc">
                  此扩展程序将能够运行未经 Google 审核的代码…
                </p>
              </div>

              <div className="us-perm-item is-muted">
                <div className="us-perm-item__top">
                  <span className="us-perm-item__name">
                    <span>允许访问文件网址</span>
                    <span className="us-perm-tag is-skip">无需</span>
                  </span>
                  <span className="us-mock-sw" aria-hidden="true">
                    <i />
                  </span>
                </div>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
