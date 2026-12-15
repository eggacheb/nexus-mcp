import { ICON_DATA_URI_SVG } from "../icon.js";
import { TOOL_SUMMARY } from "../tools.js";
import { VERSION } from "../version.js";

const TOOL_ITEMS = TOOL_SUMMARY.map(
  (tool) => `<li><b>${tool.name}</b><span>${tool.summary}</span></li>`,
).join("\n      ");

export const PANEL_BODY_HTML = `<body>
<div class="app-shell">
  <aside class="sidebar" aria-label="主导航">
    <div class="brand">
      <img src="${ICON_DATA_URI_SVG}" alt="nexus-mcp" />
      <div class="brand-meta">
        <h1>nexus-mcp</h1>
        <div class="brand-sub">
          <span class="tag" id="app-version">v${VERSION}</span>
          <span class="tag" id="hotswap-tag" hidden></span>
        </div>
      </div>
    </div>

    <nav class="nav-list">
      <button type="button" class="nav-item active" data-nav="targets">
        <span class="nav-left"><span class="nav-ico">&#9635;</span><span>目标</span></span>
        <span class="nav-pill" id="nav-targets-count">0</span>
      </button>
      <button type="button" class="nav-item" data-nav="nodes">
        <span class="nav-left"><span class="nav-ico">&#9673;</span><span>设备</span></span>
        <span class="nav-pill">1</span>
      </button>
      <button type="button" class="nav-item" data-nav="sessions">
        <span class="nav-left"><span class="nav-ico">&#8644;</span><span>会话</span></span>
        <span class="nav-pill" id="nav-sessions-count">0</span>
      </button>
      <button type="button" class="nav-item" data-nav="access">
        <span class="nav-left"><span class="nav-ico">&#9919;</span><span>入口与安全</span></span>
        <span class="nav-pill" id="nav-clients-count">0</span>
      </button>
      <button type="button" class="nav-item" data-nav="advanced">
        <span class="nav-left"><span class="nav-ico">&#9881;</span><span>高级与日志</span></span>
      </button>
    </nav>

    <div class="sidebar-foot">
      本地面板 · 停 MCP 服务不影响这块页面
    </div>
  </aside>

  <main class="workspace">
    <p class="alert" id="alert" hidden></p>

    <section class="bench" data-block="status">
      <div class="lights">
        <div class="light" id="light-executor" data-state="unavailable">
          <span class="dot"></span><div><b>执行器</b><small>读取中…</small></div>
        </div>
        <div class="light" id="light-service" data-state="down">
          <span class="dot"></span><div><b>MCP 服务</b><small>读取中…</small></div>
        </div>
        <div class="light" id="light-tunnel" data-state="unconfigured">
          <span class="dot"></span><div><b>隧道</b><small>读取中…</small></div>
        </div>
      </div>
      <div class="row" data-block="controls">
        <button id="stop" class="danger sm">停止服务</button>
        <button id="restart" class="sm">重启服务</button>
        <button id="start" class="sm">启动服务</button>
        <button id="reload" class="ghost sm">重载配置</button>
      </div>
    </section>

    <!-- 视图 1：目标（默认首屏） -->
    <section class="view-panel view-stack" id="view-targets" data-view="targets" data-block="targets">
      <div class="view-head">
        <div>
          <h3 class="view-title">项目目标（Targets）</h3>
          <p class="view-sub">为每个本地仓库登记独立 target_id，复制绑定指令发给 AI 即可按会话隔离目录。</p>
        </div>
        <button id="target-add-btn" type="button">+ 新增目标</button>
      </div>

      <div class="policy-bar">
        <label class="switch-label">
          <input id="require-target-binding" type="checkbox" />
          <span>未绑定目标时拦截（防止误操作默认目录）</span>
        </label>
        <span class="switch-sub" id="targets-policy-hint">开启后，新会话必须先调用绑定目标才允许读写或执行命令</span>
      </div>

      <div class="targets-grid" id="targets-grid">
        <div class="empty-state"><b>读取目标列表中…</b></div>
      </div>

      <section class="card" data-block="allowed-paths">
        <h2>临时外部授权目录 <small>免绑定，AI 可直接按绝对路径访问（默认只读防误改，用完随时移除）</small></h2>
        <div class="row">
          <input id="allowed-path-input" placeholder="例如 D:\goofish\study" />
          <button id="allowed-path-pick" type="button" class="ghost">选择…</button>
          <label class="switch-row" style="margin:0;white-space:nowrap;">
            <input id="allowed-path-readonly" type="checkbox" checked />
            <span>仅只读</span>
          </label>
          <button id="allowed-path-add" type="button">添加授权</button>
        </div>
        <div class="list-stack" id="allowed-paths-list" style="margin-top:12px;">
          <div class="empty-state"><b>暂无外部授权目录</b><span>添加后 AI 无需绑定即可直接读取外部参考项目。</span></div>
        </div>
      </section>

      <section class="card" data-block="root">
        <h2>默认沙箱根目录 <small>未绑定目标时的兼容兜底路径，改完立即生效并写回 config.json</small></h2>
        <div class="row">
          <input id="root-path" value="" />
          <button id="pick-root" class="ghost">选择…</button>
          <button id="save-root">保存</button>
        </div>
        <p class="hint" id="root-hint" hidden>改完立即生效，同时写回 config.json</p>
      </section>
    </section>

    <!-- 视图 2：设备（Nodes） -->
    <section class="view-panel view-stack" id="view-nodes" data-view="nodes" data-block="nodes" hidden>
      <div class="view-head">
        <div>
          <h3 class="view-title">设备与节点（Nodes）</h3>
          <p class="view-sub">查看当前运行中的本机执行节点状态，后续可按配对码纳管多台远程开发机。</p>
        </div>
        <button id="add-node-btn" type="button">+ 添加电脑</button>
      </div>

      <section class="card">
        <div class="row" style="justify-content: space-between; margin-bottom: 14px;">
          <div class="row">
            <span class="dot online"></span>
            <b style="font-size: 15px;">本机节点（local）</b>
            <span class="badge ok">在线</span>
          </div>
          <span class="tag" id="node-version">v${VERSION}</span>
        </div>
        <div class="node-card">
          <div class="stat-tile">
            <small>执行器健康度</small>
            <b id="node-executor">读取中…</b>
          </div>
          <div class="stat-tile">
            <small>当前 Shell</small>
            <b id="node-shell">auto</b>
          </div>
          <div class="stat-tile">
            <small>已登记目标 / 活跃会话</small>
            <b id="node-counts">0 目标 · 0 会话</b>
          </div>
          <div class="stat-tile">
            <small>进程 PID / 启动时间</small>
            <b id="node-runtime">—</b>
          </div>
          <div class="stat-tile" style="grid-column: 1 / -1;">
            <small>当前默认根目录</small>
            <b id="node-root">—</b>
          </div>
        </div>
      </section>
    </section>

    <!-- 视图 3：会话（Sessions） -->
    <section class="view-panel view-stack" id="view-sessions" data-view="sessions" data-block="sessions" hidden>
      <div class="view-head">
        <div>
          <h3 class="view-title">AI 会话（Sessions）</h3>
          <p class="view-sub">实时查看当前连入的网页 AI 会话，支持随时切换绑定目标或一键断开。</p>
        </div>
        <div class="inline-actions">
          <button id="sessions-filter-toggle" type="button" class="ghost sm">仅看活跃</button>
          <button id="sessions-prune" type="button" class="ghost danger sm">清理休眠</button>
          <button id="sessions-refresh" type="button" class="ghost sm">刷新会话</button>
        </div>
      </div>

      <section class="card">
        <h2>活跃与已登记会话 <small id="sessions-summary">读取中…</small></h2>
        <div class="list-stack" id="sessions-list">
          <div class="empty-state"><b>读取会话列表中…</b></div>
        </div>
      </section>
    </section>

    <!-- 视图 4：入口与安全（Access） -->
    <section class="view-panel view-stack" id="view-access" data-view="access" hidden>
      <div class="view-head">
        <div>
          <h3 class="view-title">入口与安全（Access）</h3>
          <p class="view-sub">配置外部公网入口、内置隧道、入口门禁、配对锁与已授权 AI 客户端。</p>
        </div>
      </div>

      <section class="card" data-block="public-url">
        <h2>外部公网入口 <small>支持 VPS 域名、SSH 反向隧道、Nginx/Caddy 反代</small></h2>
        <label>外部公网地址 publicUrl（留空则自动使用下方内置隧道）</label>
        <div class="row">
          <input id="public-url-input" placeholder="https://nexus.example.com" />
          <button id="save-public-url" type="button">保存公网地址</button>
          <button id="clear-public-url" type="button" class="ghost">清空</button>
          <button id="copy-public-mcp" type="button" class="ghost">复制 MCP 地址</button>
        </div>
        <p class="hint" id="public-url-hint">填好后立即生效并写入 config.json，OAuth 元数据与连接信息将优先使用此公网地址。</p>
      </section>

      <div class="grid-2">
        <section class="card" data-block="address">
          <h2>连接信息</h2>
          <label>云端要填的 MCP 地址</label>
          <div class="row">
            <input id="mcp-url" readonly value="读取中…" />
            <button id="copy-all">复制地址+令牌</button>
          </div>
          <label>令牌</label>
          <div class="row">
            <input id="mcp-token" type="password" readonly value="读取中…" />
            <button id="toggle-token" class="ghost">显示</button>
            <button id="copy-token" class="ghost">复制</button>
          </div>
          <p class="hint" id="mcp-hint">—</p>
          <label>OAuth 授权与配对锁</label>
          <a id="oauth-link" aria-disabled="true">OAuth 授权入口</a>
          <p class="hint" id="oauth-hint">—</p>
          <p class="hint" id="pairing-status">配对锁：读取中…</p>
          <div class="row">
            <button id="pairing-open" class="ghost">开放配对 5 分钟</button>
            <button id="pairing-lock" class="ghost">立即锁定</button>
            <button id="oauth-revoke-all" class="danger">吊销全部授权</button>
          </div>
        </section>

        <section class="card" data-block="tunnel">
          <h2>内置隧道 <small id="tunnel-host">单通道互斥</small></h2>
          <label>公网接入渠道（同一时刻仅启用一种）</label>
          <div class="row">
            <select id="tunnel-mode">
              <option value="none">关闭（仅本机）</option>
              <option value="quick">临时隧道（零账号，重启换域名）</option>
              <option value="tailscale">Tailscale Funnel（免买域名固定地址）</option>
              <option value="named">Cloudflare 命名隧道（自有固定域名）</option>
            </select>
            <button id="tunnel-apply">切换渠道</button>
          </div>
          <div class="row">
            <input id="tunnel-url" readonly value="未配置" />
            <button id="tunnel-probe" class="ghost">检测可达性</button>
          </div>
          <div class="row">
            <button id="tunnel-start">启动隧道</button>
            <button id="tunnel-stop" class="ghost danger">停止隧道</button>
          </div>
          <p class="hint" id="tunnel-ephemeral-note" hidden>临时域名在进程重启后会变更；长期使用建议切换为 Tailscale Funnel 或 Cloudflare 命名隧道。</p>
          <p class="hint" id="tunnel-ts-guide" hidden>
            <a id="tunnel-ts-link" href="https://tailscale.com/download" target="_blank" rel="noopener">前往 Tailscale 后台 / 下载</a>
          </p>
          <p class="hint" id="tunnel-hint">—</p>
          <p class="hint" id="tunnel-probe-result" hidden></p>
          <pre id="tunnel-tail" hidden></pre>
        </section>
      </div>

      <section class="card" data-block="ingress">
        <h2>入口门禁 <small>免重启即时生效</small></h2>
        <div class="row">
          <select id="set-ingress-mode" style="flex: 1; min-width: 220px;">
            <option value="google">google（默认，仅放行 Google 官方来源与本机直连）</option>
            <option value="any">any（兼容 ChatGPT 等其他云端连接器）</option>
          </select>
          <button id="ingress-apply" type="button" class="ghost">应用门禁</button>
        </div>
        <p class="hint" id="ingress-blocked">入口门禁：读取中…</p>
      </section>

      <section class="card" data-block="oauth-clients">
        <div class="row" style="justify-content: space-between; margin-bottom: 10px;">
          <h2 style="margin: 0;">已授权 AI 客户端 <small id="oauth-clients-summary">读取中…</small></h2>
          <button id="oauth-clients-refresh" type="button" class="ghost sm">刷新列表</button>
        </div>
        <div class="list-stack" id="oauth-clients-list">
          <div class="empty-state"><b>读取已授权客户端中…</b></div>
        </div>
      </section>
    </section>

    <!-- 视图 5：高级与日志（Advanced） -->
    <section class="view-panel view-stack" id="view-advanced" data-view="advanced" hidden>
      <div class="view-head">
        <div>
          <h3 class="view-title">高级与日志（Advanced）</h3>
          <p class="view-sub">管理上游 MCP 聚合、命令策略、运行参数与实时服务日志。</p>
        </div>
      </div>

      <section class="card wide" data-block="upstreams">
        <h2>上游 MCP <small id="upstreams-summary">读取中…</small></h2>
        <div class="row">
          <button id="up-add-btn">新增上游 MCP</button>
          <button id="upstreams-refresh-all" class="ghost">刷新全部上游目录</button>
          <div class="up-media-bar">
            <span class="hint" style="margin: 0;">图片内存链上限（MiB）：单张（1–40）</span>
            <input id="up-media-max-image" type="number" min="1" max="40" step="1" title="允许 1–40 MiB，默认 20" />
            <span class="hint" style="margin: 0;">总计（1–512，≥单张）</span>
            <input id="up-media-max-total" type="number" min="1" max="512" step="1" title="允许 1–512 MiB 且不小于单张上限，默认 128" />
            <button id="up-media-save" class="ghost">保存上限</button>
          </div>
        </div>
        <div id="upstreams-list" class="up-list"></div>
        <div id="upstream-form" class="up-form" hidden>
          <div>
            <label>上游 ID（字母/数字/_/-，1–32 位）</label>
            <input id="up-id" placeholder="如 mcphub" />
          </div>
          <div>
            <label>传输类型</label>
            <select id="up-transport">
              <option value="streamable-http">streamable-http（默认）</option>
              <option value="sse">sse（旧版 SSE）</option>
            </select>
          </div>
          <div class="full">
            <label>上游地址 URL（仅允许 https:// 或本机回环 http://）</label>
            <input id="up-url" placeholder="http://127.0.0.1:3000/mcp/dev" />
            <p class="hint" id="up-url-hint" hidden>编辑态下未改动此框时将保留原地址（含原查询串），避免脱敏展示覆盖原值。</p>
          </div>
          <div>
            <label>工具名前缀 prefix（留空默认用上游 ID）</label>
            <input id="up-prefix" placeholder="如 mcphub（勾下方「不加前缀」时可留空）" />
          </div>
          <div>
            <label>单次调用超时 timeoutMs（毫秒，留空沿用默认）</label>
            <input id="up-timeout" type="number" min="1" step="1" placeholder="留空沿用默认" />
          </div>
          <div class="full">
            <label>运行边界提示（可选）</label>
            <input id="up-hint" maxlength="200" placeholder="如：运行在本机 Windows，文件路径相对宿主机而非沙箱根" />
          </div>
          <div>
            <label>工具白名单 allow（一行一条 * 通配，留空不限制）</label>
            <textarea id="up-allow" rows="3" placeholder="如 fetch-*"></textarea>
          </div>
          <div>
            <label>工具黑名单 deny（一行一条 * 通配，优先于 allow）</label>
            <textarea id="up-deny" rows="3" placeholder="如 *-delete"></textarea>
          </div>
          <div class="full up-options">
            <label class="up-check">
              <input id="up-no-prefix" type="checkbox" />
              <span>不加前缀<small>保留上游原工具名，如 mcphub 已自带前缀时勾选</small></span>
            </label>
            <label class="up-check">
              <input id="up-enabled" type="checkbox" checked />
              <span>立即启用<small>取消勾选仅保存配置，暂不连接</small></span>
            </label>
          </div>
          <div class="full">
            <label>静态请求头 headers（密文只写不回显；编辑态留空保持原值）</label>
            <div id="up-headers-list"></div>
            <div class="row" style="margin-top: 8px;">
              <button id="up-add-header" type="button" class="ghost">添加请求头</button>
            </div>
          </div>
          <div class="full row">
            <button id="up-save" type="button">保存上游</button>
            <button id="up-cancel" type="button" class="ghost">取消</button>
          </div>
        </div>
      </section>

      <div class="grid-2">
        <section class="card" data-block="settings">
          <h2>快捷设置 <small>保存即生效，同时写回 config.json</small></h2>
          <div class="settings-grid">
            <div>
              <label>shell（bash 与 job_* 用的 shell）</label>
              <select id="set-shell">
                <option value="auto">auto（自动检测）</option>
              </select>
            </div>
            <div>
              <label>日志等级 logLevel（免重启即时生效）</label>
              <select id="set-log-level">
                <option value="debug">debug（排障详情，含 tool.start / ipc.done）</option>
                <option value="info">info（默认，工具摘要与管控事件）</option>
                <option value="warn">warn（仅告警与错误）</option>
                <option value="error">error（仅严重错误）</option>
              </select>
            </div>
            <div>
              <label>单工具输出上限 maxOutputBytes（字节）</label>
              <input id="set-max-output" type="number" min="1" step="1" />
            </div>
            <div>
              <label>单条命令默认超时 defaultTimeoutMs（毫秒）</label>
              <input id="set-timeout" type="number" min="1" step="1" />
            </div>
            <div class="full">
              <label>隧道公网地址 tunnelUrl（留空清除）</label>
              <input id="set-tunnel-url" placeholder="https://nexus.example.com/" />
            </div>
            <div>
              <label>命令白名单（一行一条，留空关闭）</label>
              <textarea id="set-allow" rows="3" placeholder="git *&#10;npm run *&#10;cargo *"></textarea>
            </div>
            <div>
              <label>命令黑名单（一行一条，命中即拒）</label>
              <textarea id="set-deny" rows="3" placeholder="git push --force*"></textarea>
            </div>
            <div class="full">
              <label>白名单未命中时</label>
              <select id="set-on-unmatched">
                <option value="deny">deny（默认，拒绝）</option>
                <option value="allow">allow（放行）</option>
              </select>
            </div>
          </div>
          <div class="row" style="margin-top: 14px;">
            <button id="save-settings">保存快捷设置</button>
          </div>
          <p class="hint">命令闸门对下一次 bash / job_start 调用立即生效。panelPort、transport、token 不在这里改：直接改 config.json 后点「重载配置」。</p>
        </section>

        <section class="card" data-block="tools">
          <h2>可用工具 <small>${TOOL_SUMMARY.length} 个</small></h2>
          <ul class="tools">
            ${TOOL_ITEMS}
          </ul>
          <div id="upstream-tools-box" hidden style="margin-top: 12px; padding-top: 10px; border-top: 1px solid var(--line);">
            <div class="up-tools-head">
              <p class="hint" id="upstream-tools-title" style="margin: 0;">已聚合上游工具</p>
              <input id="upstream-tools-filter" type="search" placeholder="筛工具名 / 上游..." />
            </div>
            <ul class="up-tools-list" id="upstream-tools-list"></ul>
          </div>
        </section>

        <section class="card wide" data-block="logs">
          <h2>最近日志 <small>最近 100 行，令牌已抹掉</small></h2>
          <div class="row">
            <input id="log-filter" placeholder="筛关键字，比如 debug / warn / sid= / read" />
            <button id="log-new" class="ghost" hidden>有新日志</button>
          </div>
          <pre id="logs">读取中…</pre>
        </section>
      </div>
    </section>
  </main>
</div>

<!-- 新增/编辑目标弹窗 -->
<div class="modal-backdrop" id="target-modal" hidden>
  <div class="modal-card" role="dialog" aria-modal="true" aria-labelledby="target-modal-title">
    <div class="modal-head">
      <h3 id="target-modal-title">新增目标</h3>
      <button type="button" class="ghost sm" id="target-modal-close">关闭</button>
    </div>
    <label for="target-id">目标 ID（字母/数字开头，支持 . _ -）</label>
    <input id="target-id" placeholder="如 web-app 或 nexus-mcp" />
    <label for="target-label">展示名称（可选）</label>
    <input id="target-label" placeholder="如 前端仓库 / 核心服务" />
    <label for="target-path">本地目录路径</label>
    <div class="row">
      <input id="target-path" placeholder="选择或输入绝对路径" />
      <button type="button" class="ghost" id="target-pick">选择…</button>
    </div>
    <div class="modal-foot">
      <button type="button" class="ghost" id="target-cancel">取消</button>
      <button type="button" id="target-save">保存目标</button>
    </div>
  </div>
</div>

<!-- Phase 2 添加电脑预览弹窗 -->
<div class="modal-backdrop" id="node-modal" hidden>
  <div class="modal-card" role="dialog" aria-modal="true" aria-labelledby="node-modal-title">
    <div class="modal-head">
      <h3 id="node-modal-title">添加远程电脑（Phase 2 预览）</h3>
      <button type="button" class="ghost sm" id="node-modal-close">关闭</button>
    </div>
    <p class="hint" style="margin-top: 0;">Phase 2 将开放轻量客户端与一次性配对码接入，只需 3 步把家里的 Windows / macOS / Linux 开发机接入同一工作台：</p>
    <ol class="preview-steps">
      <li>在目标电脑一键下载单文件 <code>nexus-node</code> 执行客户端（零依赖）。</li>
      <li>在本工作台生成 5 分钟有效的 6 位配对码，客户端回连建立加密通道。</li>
      <li>在「目标」页为该电脑勾选项目目录，AI 对话即可通过 <code>target_id</code> 跨机切换。</li>
    </ol>
    <div class="code-box">预览接入命令：nexus-node join --hub &lt;你的公网入口&gt; --code &lt;6位配对码&gt;</div>
    <div class="modal-foot">
      <button type="button" id="node-modal-ok">知道了</button>
    </div>
  </div>
</div>
`;
