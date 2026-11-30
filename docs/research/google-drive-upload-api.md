# Windows 本机图片上传/同步到个人 Google Drive 的官方 API 与桌面同步调研

- **调研日期**：2026-11-30
- **调研目标**：评估将本地图片同步/上传到个人 `@gmail.com` Google Drive 供云端 AI 读图的工程门槛，与「远程计算机联网 + `nexus-mcp` 隧道一次性直拉」方案做取舍对照。

---

## 1. Google Drive REST API v3（官方上传接口）

Google Drive 提供官方 HTTP 上传 API，但**面向个人 `@gmail.com` 账号并非零配置**：

- **上传端点**（[Upload file data | Google Drive](https://developers.google.com/workspace/drive/api/guides/manage-uploads)）：
  - `POST https://www.googleapis.com/upload/drive/v3/files?uploadType=media`（≤ 5 MB 简单上传，不带文件名/目录等元数据）
  - `POST https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart`（≤ 5 MB，RFC 2387 `multipart/related`，可同时带 `name`、`parents` 与图片二进制）
  - `POST https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable`（> 5 MB 断点续传，会话 URI 有效期 1 周，分片须为 256 KiB 整数倍）
- **最小权限 Scope**（[Choose Google Drive API scopes](https://developers.google.com/workspace/drive/api/guides/api-specific-auth)）：
  - `https://www.googleapis.com/auth/drive.file`（Non-sensitive）：仅能创建与管理本应用自身创建的文件，适合上传场景。
  - `https://www.googleapis.com/auth/drive`（Restricted）：访问全部云盘文件，公开分发需过年度 CASA 安全评估（[OAuth Verification FAQ](https://support.google.com/cloud/answer/13463817?hl=en)）。
- **个人 `@gmail.com` 账号的 OAuth 门槛**：
  - 必须在 Google Cloud Console 建项目、启用 Drive API 并配置 Google Auth Platform 生成 Desktop OAuth Client（[Get started with the Google Auth Platform](https://support.google.com/cloud/answer/15544987?hl=en)、[Manage OAuth Clients](https://support.google.com/cloud/answer/15549257?hl=en)）。
  - `External + Testing` 状态下，超出基本身份 scope 的 **refresh token 7 天强制过期**（[Manage App Audience](https://support.google.com/cloud/answer/15549945?hl=en)、[Using OAuth 2.0](https://developers.google.com/identity/protocols/oauth2)）。
  - 2026 年 Google Auth Platform 新增 **Personal Mode（个人模式）**：仅限项目创建者本人单账号登录，免 OAuth 审核、免 7 天过期、无“未验证应用”警告（单向选择不可切回 External/Internal）（[Get started with the Google Auth Platform](https://support.google.com/cloud/answer/15544987?hl=en)）。
  - 另需注意：OAuth Client 连续 6 个月无令牌活动会被自动删除（[Manage OAuth Clients](https://support.google.com/cloud/answer/15549257?hl=en)）。
- **Service Account（服务账号）对个人 `@gmail.com` 彻底不可用**：
  - Google 官方明确服务账号**没有存储配额、不能拥有文件**，向个人 My Drive 写入会直接报 `403 storageQuotaExceeded`（[Resolve errors | Google Drive](https://developers.google.com/workspace/drive/api/guides/handle-errors)、[Workspace Admin Community](https://support.google.com/a/thread/356725163/google-service-account-drive-storage-is-full-despite-the-only-files-being-very-small-1mb-total?hl=en)）。Shared Drives 与 Domain-wide Delegation 均仅限付费 Google Workspace 组织账号。
- **2027-02-01 AI Agent 访问政策节点**：
  - Google 已推出官方 [Google Workspace CLI (`gwscli`)](https://developers.google.com/workspace/guides/workspace-cli) 与托管 [Drive MCP Server (`drivemcp.googleapis.com`)](https://developers.google.com/workspace/drive/api/reference/mcp)；配额文档注明 **2027-02-01 起**，访问 Workspace 数据的 AI Agent 须统一使用官方 Workspace MCP Servers 或 CLI（[Drive API and MCP server quotas](https://developers.google.com/workspace/drive/api/guides/quotas)）。

---

## 2. Google Drive for Desktop 与 `rclone`

- **Google Drive for Desktop 无官方 CLI 或同步 API**：
  - Windows 客户端完全靠后台文件系统监听自动同步，没有触发同步、查询上传完成状态或获取云端 `fileId` 的本地 CLI/API（[Pause Google Drive desktop syncing using cmd](https://support.google.com/drive/thread/352645577/pause-google-drive-desktop-syncing-using-cmd?hl=en)、[Use Google Drive for desktop](https://support.google.com/drive/answer/10838124?hl=en)）。
  - 镜像本地非 `My Drive` 文件夹时，文件会出现在网页端「Computers（计算机）」标签页而非 `My Drive` 根目录（[Stream & mirror files](https://support.google.com/drive/answer/13401938?hl=en)）。
- **`rclone` 同样无法免去自建 Google Cloud OAuth 凭据**：
  - `rclone` 官方文档（2026-11-06 更新）明确其内置共享 `client_id` 在 2026 年退役停用，个人使用必须自行在 Google Cloud Console 创建 OAuth 凭据（[Google drive - Rclone](https://rclone.org/drive/)）。

---

## 3. 选型结论

对于个人自用的 `nexus-mcp` 而言，Google Drive 路线无论是 REST API 还是 `rclone` 都要额外交给用户维护一套 Google Cloud 项目与 OAuth 凭据，而 Drive for Desktop 又缺少同步完成回执 API。既然远程计算机联网已开启，**直接复用 `nexus-mcp` 现有隧道签发阅后即焚的临时下载链接给远程计算机直拉原图**，实现更轻、延迟更低、且零额外外部账号依赖。
