import { Badge, Card, CardHead, Segmented } from "../../components/ui";

export type UserscriptPreviewTab = "widget" | "permission";
export type UserscriptBrowserKind = "chrome" | "edge";

const PREVIEW_TABS: { value: UserscriptPreviewTab; label: string }[] = [
  { value: "widget", label: "悬浮卡效果" },
  { value: "permission", label: "权限开关位置" },
];

const EXT_URL_BY_BROWSER: Record<UserscriptBrowserKind, string> = {
  chrome: "chrome://extensions/?id=dhdgffkkebhmkfjojejmpbldmpobfkfo",
  edge: "edge://extensions/?id=iikmkjmpaadaobahmlepeloendndfphd",
};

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

  return (
    <Card className="us-preview-card">
      <CardHead
        title="效果图预览"
        meta={
          previewTab === "widget"
            ? "安装后在 Gemini 网页中的实时效果"
            : `${browserLabel} 油猴扩展详情页开关位置`
        }
        trailing={
          <Segmented
            size="sm"
            value={previewTab}
            options={PREVIEW_TABS}
            onChange={onPreviewTabChange}
          />
        }
      />

      <div className="us-preview-stage">
        <div
          className="us-browser"
          aria-label={
            previewTab === "widget"
              ? "Gemini 页面悬浮卡效果图"
              : "油猴扩展权限设置页示意图"
          }
        >
          {/* 仿真浏览器顶栏 */}
          <div className="us-browser__bar">
            <span className="us-browser__dots" aria-hidden="true">
              <i />
              <i />
              <i />
            </span>
            <div className="us-browser__addr">
              {previewTab === "widget"
                ? "gemini.google.com/app"
                : EXT_URL_BY_BROWSER[browser]}
            </div>
          </div>

          {previewTab === "widget" ? (
            <div className="us-gemini-scene">
              {/* 左侧：仿真 Gemini 对话与自动注入输入框 */}
              <div className="us-gemini-main">
                <div className="us-gemini-top">
                  <span className="us-gemini-brand">Gemini</span>
                  <span className="us-gemini-model">2.5 Pro</span>
                </div>

                <div className="us-gemini-thread">
                  <div className="us-chat-user">
                    <span className="us-chat-mention">{effectiveMention}</span>
                    <span>帮我看下当前项目目录结构</span>
                  </div>

                  <div className="us-chat-ai">
                    <div className="us-chat-tool">
                      <span className="us-chat-tool__dot" />
                      <span>
                        已自动路由至 {effectiveMention.replace(/^@/, "")} · list_dir
                      </span>
                    </div>
                    <div className="us-chat-lines" aria-hidden="true">
                      <span style={{ width: "86%" }} />
                      <span style={{ width: "64%" }} />
                    </div>
                  </div>
                </div>

                <div className="us-gemini-composer">
                  <span className="us-gemini-composer__plus" aria-hidden="true">
                    +
                  </span>
                  <div className="us-gemini-composer__text">
                    <span className="us-chat-mention is-sm">{effectiveMention}</span>
                    <span className="us-gemini-composer__ph">
                      发消息自动前置，无需手打…
                    </span>
                  </div>
                  <span className="us-gemini-composer__send" aria-hidden="true">
                    ↑
                  </span>
                </div>
              </div>

              {/* 右上角：1:1 仿真悬浮控制卡 */}
              <div className="us-float-widget">
                <div className="us-mock-head">
                  <svg
                    className="us-mock-sparkle"
                    viewBox="0 0 24 24"
                    fill="currentColor"
                    aria-hidden="true"
                  >
                    <path d="M12 2C12 7.5 16.5 12 22 12C16.5 12 12 16.5 12 22C12 16.5 7.5 12 2 12C7.5 12 12 7.5 12 2Z" />
                  </svg>
                  <span className="us-mock-title">Gemini</span>
                  <span className="us-mock-pill us-mock-pill--blue">ULTRA</span>
                  <span className="us-mock-pill us-mock-pill--green">M</span>
                </div>

                <div className="us-mock-quota">
                  <div className="us-mock-quota__top">
                    <span>当前用量</span>
                    <strong>3.8%</strong>
                  </div>
                  <div className="us-mock-bar">
                    <div className="us-mock-bar__fill" style={{ width: "18%" }} />
                  </div>
                </div>

                <div className="us-mock-row">
                  <span>锁定 High</span>
                  <span className="us-mock-switch is-on" />
                </div>

                <div className="us-mock-row">
                  <span>自动放行</span>
                  <span className="us-mock-switch" />
                </div>

                <div className="us-mock-row us-mock-row--highlight">
                  <div className="us-mock-row__top">
                    <span className="us-mock-row__title">
                      <span>自动注入 MCP</span>
                      <span className="us-mock-pill us-mock-pill--green">首条</span>
                    </span>
                    <span className="us-mock-switch is-green" />
                  </div>
                  <div className="us-mock-input">
                    <span className="us-mock-input__val">{effectiveMention}</span>
                    <span className="us-mock-input__tag">可改</span>
                  </div>
                </div>
              </div>
            </div>
          ) : (
            <div className="us-ext-scene">
              <div className="us-ext-hero">
                <div className="us-ext-logo" aria-hidden="true">
                  <i />
                  <i />
                </div>
                <div className="us-ext-hero__info">
                  <strong>Tampermonkey</strong>
                  <span>扩展程序详情 · {browserLabel}</span>
                </div>
                <span className="us-mock-switch is-on" />
              </div>

              <div className="us-ext-list">
                <div className="us-ext-item is-target">
                  <div className="us-ext-item__row">
                    <span className="us-ext-item__label">
                      <span>允许运行用户脚本</span>
                      <Badge tone="warning">必须开启</Badge>
                    </span>
                    <span className="us-mock-switch is-on" />
                  </div>
                  <p className="us-ext-item__desc">
                    此扩展程序将能够运行未经 Google
                    审核的代码。这可能不安全，仅在您清楚了解相关风险并确认操作安全的情况下，才应启用此功能。
                  </p>
                </div>

                <div className="us-ext-item is-skip">
                  <div className="us-ext-item__row">
                    <span className="us-ext-item__label">
                      <span>允许访问文件网址</span>
                      <Badge tone="neutral">无需开启</Badge>
                    </span>
                    <span className="us-mock-switch" />
                  </div>
                  <p className="us-ext-item__desc">
                    本机一键安装走临时 HTTP 链接，无需放开本地文件访问权限。
                  </p>
                </div>

                <div className="us-ext-item is-ghost" aria-hidden="true">
                  <div className="us-ext-item__row">
                    <span className="us-ext-item__label">在无痕模式下启用</span>
                    <span className="us-mock-switch" />
                  </div>
                </div>
              </div>
            </div>
          )}
        </div>

        <p className="us-preview-caption">
          {previewTab === "widget"
            ? "实时联动左侧「连接器自动注入」名称配置；发送前若已手打 @前缀 不会重复叠加。"
            : "打开「允许运行用户脚本」后重启浏览器，即可通过第 3 步一键安装并生效。"}
        </p>
      </div>
    </Card>
  );
}
